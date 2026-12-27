//! MCP over a WebSocket (`"type": "ws"`): each JSON-RPC message is a text
//! message, both ways, on one connection. Headers, sign-in tokens, proxies,
//! TLS and refused connections are those of [`McpHttpClient`], whose request
//! is upgraded; the frames (RFC 6455) are read and written here.

use std::fmt;
use std::io;
use std::io::Read as _;
use std::time::Duration;

use reqwest::header::{CONNECTION, UPGRADE};
use reqwest::{StatusCode, Upgraded};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value as JsonValue};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::mcp_client::McpRemoteTransport;
use crate::mcp_http::{invalid_data, matching_sse_message, transport_error, McpHttpClient};
use crate::mcp_stdio::{
    JsonRpcId, JsonRpcRequest, JsonRpcResponse, McpInitializeParams, McpInitializeResult,
};
use crate::tool_images::base64;

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to look for news on the connection before a request.
const ENDED_CHECK: Duration = Duration::from_millis(20);
/// A larger message is refused rather than held in memory.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

const TEXT: u8 = 0x1;
const CLOSE: u8 = 0x8;
const PING: u8 = 0x9;
const PONG: u8 = 0xa;

pub(crate) struct McpWsClient {
    server_name: String,
    socket: Upgraded,
    /// Bytes read that no whole frame was made of yet. A read that is given
    /// up on halfway loses nothing.
    unread: Vec<u8>,
    /// The parts so far of a message sent in several frames.
    partial: Vec<u8>,
    ended: bool,
}

impl fmt::Debug for McpWsClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpWsClient")
            .field("server_name", &self.server_name)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl McpWsClient {
    pub(crate) async fn connect(
        server_name: &str,
        transport: &McpRemoteTransport,
    ) -> io::Result<Self> {
        let http = McpHttpClient::connect(server_name, transport).await?;
        let key = base64(&random_bytes::<16>()?);
        let request = http
            .client
            .get(http_url(&transport.url)?)
            .headers(http.headers.clone())
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Protocol", "mcp")
            .header("Sec-WebSocket-Key", &key);
        let open = async {
            let response = request.send().await.map_err(transport_error)?;
            if response.status() != StatusCode::SWITCHING_PROTOCOLS {
                // Says so of a refused sign-in or an error status.
                let status = http.check_status(response).await?.status();
                return Err(invalid_data(format!(
                    "the server answered HTTP {status}; is it a WebSocket server?"
                )));
            }
            let accepted = response
                .headers()
                .get("Sec-WebSocket-Accept")
                .is_some_and(|value| value.as_bytes() == accept_key(&key).as_bytes());
            if !accepted {
                return Err(invalid_data("the server's WebSocket handshake is wrong"));
            }
            response.upgrade().await.map_err(transport_error)
        };
        let socket = tokio::time::timeout(OPEN_TIMEOUT, open)
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the server did not open the WebSocket",
                )
            })??;
        Ok(Self {
            server_name: server_name.to_string(),
            socket,
            unread: Vec::new(),
            partial: Vec::new(),
            ended: false,
        })
    }

    pub(crate) async fn initialize(
        &mut self,
        id: JsonRpcId,
        params: McpInitializeParams,
    ) -> io::Result<JsonRpcResponse<McpInitializeResult>> {
        let response = self.request(id, "initialize", Some(params)).await?;
        if response.result.is_some() {
            let done = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
            self.send(TEXT, done.to_string().as_bytes()).await?;
        }
        Ok(response)
    }

    pub(crate) async fn request<TParams: Serialize, TResult: DeserializeOwned>(
        &mut self,
        id: JsonRpcId,
        method: &str,
        params: Option<TParams>,
    ) -> io::Result<JsonRpcResponse<TResult>> {
        let body = serde_json::to_vec(&JsonRpcRequest::new(id.clone(), method, params))
            .map_err(invalid_data)?;
        self.send(TEXT, &body).await?;
        loop {
            let message = self.next_message().await?;
            self.observe(&message).await?;
            if let Some(answer) = matching_sse_message(&message, &id) {
                return serde_json::from_value(answer).map_err(invalid_data);
            }
        }
    }

    /// Whether the server closed the connection while nothing was asked: a
    /// request sent now would never be answered. What came meanwhile is
    /// read past.
    pub(crate) async fn has_ended(&mut self) -> bool {
        while !self.ended {
            match tokio::time::timeout(ENDED_CHECK, self.next_message()).await {
                Ok(Ok(message)) => self.ended = self.observe(&message).await.is_err(),
                Ok(Err(_)) => self.ended = true,
                Err(_) => break,
            }
        }
        self.ended
    }

    pub(crate) async fn shutdown(&mut self) {
        if !self.ended {
            self.ended = true;
            // 1000: a normal end.
            let _ = tokio::time::timeout(
                Duration::from_secs(1),
                self.send(CLOSE, &1000_u16.to_be_bytes()),
            )
            .await;
        }
    }

    /// Answers the server's own requests (`ping`, questions for the user)
    /// and passes on its notifications.
    async fn observe(&mut self, message: &str) -> io::Result<()> {
        let Ok(value) = serde_json::from_str::<JsonValue>(message) else {
            return Ok(());
        };
        if let Some(answer) = crate::mcp_elicitation::respond(&self.server_name, &value).await {
            self.send(TEXT, answer.to_string().as_bytes()).await?;
        }
        crate::mcp_events::observe(&self.server_name, &value);
        Ok(())
    }

    async fn send(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let frame = client_frame(opcode, payload, random_bytes()?);
        self.socket.write_all(&frame).await?;
        self.socket.flush().await
    }

    async fn next_message(&mut self) -> io::Result<String> {
        loop {
            while let Some(frame) = take_frame(&mut self.unread)? {
                match frame.opcode {
                    PING => self.send(PONG, &frame.payload).await?,
                    PONG => {}
                    CLOSE => {
                        self.ended = true;
                        return Err(closed());
                    }
                    _ => {
                        if self.partial.len() + frame.payload.len() > MAX_MESSAGE {
                            return Err(too_large());
                        }
                        self.partial.extend_from_slice(&frame.payload);
                        if frame.last {
                            let message = std::mem::take(&mut self.partial);
                            return String::from_utf8(message).map_err(invalid_data);
                        }
                    }
                }
            }
            if self.socket.read_buf(&mut self.unread).await? == 0 {
                self.ended = true;
                return Err(closed());
            }
        }
    }
}

fn closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the MCP server closed the WebSocket",
    )
}

fn too_large() -> io::Error {
    invalid_data("the MCP server sent a message of more than 64 MB")
}

/// `ws://` and `wss://` as what they are before the upgrade.
fn http_url(url: &str) -> io::Result<String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(invalid_data("the server's URL is not valid"));
    };
    match scheme.to_ascii_lowercase().as_str() {
        "ws" | "http" => Ok(format!("http://{rest}")),
        "wss" | "https" => Ok(format!("https://{rest}")),
        _ => Err(invalid_data(
            "a WebSocket server's URL starts with ws:// or wss://",
        )),
    }
}

/// What a server that speaks WebSocket answers to `key`.
fn accept_key(key: &str) -> String {
    let mut hash = Sha1::new();
    hash.update(key.as_bytes());
    hash.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64(&hash.finalize())
}

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    #[cfg(unix)]
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    #[cfg(not(unix))]
    for chunk in bytes.chunks_mut(8) {
        use std::hash::{BuildHasher, Hasher};
        // Seeded by the system; masks and handshake keys are no secrets.
        let random = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
            .to_le_bytes();
        chunk.copy_from_slice(&random[..chunk.len()]);
    }
    Ok(bytes)
}

fn client_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | opcode);
    match (u8::try_from(payload.len()), u16::try_from(payload.len())) {
        (Ok(len @ 0..=125), _) => frame.push(0x80 | len),
        (_, Ok(len)) => {
            frame.push(0x80 | 126);
            frame.extend(len.to_be_bytes());
        }
        _ => {
            frame.push(0x80 | 127);
            frame.extend((payload.len() as u64).to_be_bytes());
        }
    }
    frame.extend(mask);
    frame.extend(payload.iter().zip(mask.iter().cycle()).map(|(a, b)| a ^ b));
    frame
}

#[derive(Debug, PartialEq, Eq)]
struct Frame {
    last: bool,
    opcode: u8,
    payload: Vec<u8>,
}

/// Takes the first frame off `bytes`; `None` while it is not whole.
fn take_frame(bytes: &mut Vec<u8>) -> io::Result<Option<Frame>> {
    let [first, second, rest @ ..] = bytes.as_slice() else {
        return Ok(None);
    };
    let (len, mut head) = match second & 0x7f {
        126 => match rest {
            [a, b, ..] => (u64::from(u16::from_be_bytes([*a, *b])), 4),
            _ => return Ok(None),
        },
        127 => match rest.first_chunk::<8>() {
            Some(len) => (u64::from_be_bytes(*len), 10),
            None => return Ok(None),
        },
        len => (u64::from(len), 2),
    };
    let len = usize::try_from(len)
        .ok()
        .filter(|len| *len <= MAX_MESSAGE)
        .ok_or_else(too_large)?;
    let mask = if second & 0x80 == 0 {
        None
    } else {
        let mask = bytes[head..].first_chunk::<4>().copied();
        if mask.is_none() {
            return Ok(None);
        }
        head += 4;
        mask
    };
    if bytes.len() < head + len {
        return Ok(None);
    }
    let (last, opcode) = (first & 0x80 != 0, first & 0x0f);
    let mut payload = bytes[head..head + len].to_vec();
    bytes.drain(..head + len);
    if let Some(mask) = mask {
        for (byte, mask) in payload.iter_mut().zip(mask.iter().cycle()) {
            *byte ^= mask;
        }
    }
    Ok(Some(Frame {
        last,
        opcode,
        payload,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    use super::{accept_key, client_frame, http_url, take_frame, Frame, CLOSE, PING, PONG, TEXT};
    use crate::config::{
        ConfigSource, McpServerConfig, McpWebSocketServerConfig, ScopedMcpServerConfig,
    };
    use crate::mcp_stdio::McpServerManager;

    #[test]
    fn the_handshake_answer_is_the_one_of_the_rfc() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert_eq!(
            http_url("wss://a.example/x").unwrap(),
            "https://a.example/x"
        );
        assert_eq!(http_url("ws://a.example").unwrap(), "http://a.example");
        assert!(http_url("ftp://a.example").is_err());
    }

    #[test]
    fn frames_of_every_length_come_back_and_cut_ones_wait() {
        for len in [0, 125, 126, 65_535, 65_536] {
            let payload = vec![7; len];
            let whole = client_frame(TEXT, &payload, [1, 2, 3, 4]);
            let mut cut = whole[..whole.len() - 1].to_vec();
            assert_eq!(take_frame(&mut cut).unwrap(), None);
            let mut two = [whole.clone(), whole].concat();
            for _ in 0..2 {
                let frame = Frame {
                    last: true,
                    opcode: TEXT,
                    payload: payload.clone(),
                };
                assert_eq!(take_frame(&mut two).unwrap(), Some(frame));
            }
            assert!(two.is_empty());
        }
        // A length no message has is refused, not waited for.
        let mut huge = vec![0x81, 127, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        assert!(take_frame(&mut huge).is_err());
    }

    fn server_frame(first: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![first, 126];
        frame.extend(u16::try_from(payload.len()).unwrap().to_be_bytes());
        frame.extend(payload);
        frame
    }

    async fn handshake(socket: &mut BufReader<TcpStream>) -> bool {
        let mut key = String::new();
        let mut allowed = false;
        loop {
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            if line.trim().is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap_or((&line, ""));
            match name.to_ascii_lowercase().as_str() {
                "sec-websocket-key" => key = value.trim().to_string(),
                "authorization" => allowed = value.trim() == "Bearer t",
                _ => {}
            }
        }
        let head = if allowed {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {}\r\n\r\n",
                accept_key(&key)
            )
        } else {
            "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n".to_string()
        };
        socket.get_mut().write_all(head.as_bytes()).await.unwrap();
        allowed
    }

    /// A server with one `echo` tool. A connection ends after `calls` tool
    /// calls, as when a server restarts.
    async fn server(calls: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                if !handshake(&mut socket).await {
                    continue;
                }
                let (mut bytes, mut left, mut ponged) = (Vec::new(), calls, false);
                while left > 0 && socket.read_buf(&mut bytes).await.unwrap() > 0 {
                    while let Some(frame) = take_frame(&mut bytes).unwrap() {
                        if frame.opcode == PONG {
                            ponged = true;
                        }
                        let Ok(body) = serde_json::from_slice::<Value>(&frame.payload) else {
                            continue;
                        };
                        let result = match body["method"].as_str().unwrap_or_default() {
                            "initialize" => json!({
                                "protocolVersion": "2025-06-18",
                                "capabilities": {"tools": {}},
                                "serverInfo": {"name": "sock", "version": "1"},
                            }),
                            "tools/list" => json!({"tools": [
                                {"name": "echo", "inputSchema": {"type": "object"}},
                            ]}),
                            "tools/call" => {
                                left -= 1;
                                assert!(ponged, "a ping is answered");
                                json!({"content": [
                                    {"type": "text", "text": body["params"]["arguments"]["text"]},
                                ]})
                            }
                            _ => continue,
                        };
                        let answer = json!({"jsonrpc": "2.0", "id": body["id"], "result": result})
                            .to_string();
                        // A ping, then the answer in two frames.
                        let (a, b) = answer.as_bytes().split_at(answer.len() / 2);
                        let mut out = server_frame(0x80 | PING, b"hi");
                        out.extend(server_frame(TEXT, a));
                        out.extend(server_frame(0x80, b));
                        socket.get_mut().write_all(&out).await.unwrap();
                    }
                }
                let bye = server_frame(0x80 | CLOSE, &[3, 232]);
                let _ = socket.get_mut().write_all(&bye).await;
            }
        });
        url
    }

    fn servers(url: String, token: &str) -> BTreeMap<String, ScopedMcpServerConfig> {
        BTreeMap::from([(
            "sock".to_string(),
            ScopedMcpServerConfig {
                required: false,
                scope: ConfigSource::Local,
                config: McpServerConfig::Ws(McpWebSocketServerConfig {
                    url,
                    headers: BTreeMap::from([(
                        "Authorization".to_string(),
                        format!("Bearer {token}"),
                    )]),
                    headers_helper: None,
                }),
            },
        )])
    }

    #[tokio::test]
    async fn tools_can_be_called_also_after_the_server_closed_the_connection() {
        for calls in [100, 1] {
            let mut manager = McpServerManager::from_servers(&servers(server(calls).await, "t"));
            let tools = manager.discover_tools().await.expect("tools");
            assert_eq!(tools[0].qualified_name, "mcp__sock__echo");
            for text in ["one", "zwölf"] {
                let answer = manager
                    .call_tool("mcp__sock__echo", Some(json!({ "text": text })))
                    .await
                    .expect("call");
                let result = serde_json::to_value(answer.result.unwrap()).unwrap();
                assert_eq!(result["content"][0]["text"], text);
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            manager.shutdown().await.expect("shutdown");
        }
    }

    #[tokio::test]
    async fn a_refused_sign_in_is_said_to_be_one() {
        let mut manager = McpServerManager::from_servers(&servers(server(1).await, "wrong"));
        let error = manager.discover_tools().await.unwrap_err().to_string();
        assert!(error.contains("authentication failed"), "{error}");
    }
}
