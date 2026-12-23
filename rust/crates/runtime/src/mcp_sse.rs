//! The older HTTP+SSE transport for MCP servers (spec 2024-11-05), which
//! some servers still speak (`"type": "sse"`).
//!
//! A GET opens an event stream that stays open for the session. Its first
//! event, `endpoint`, names the address requests are POSTed to; the answers
//! come back on the stream, not in the POST's response. Headers, sign-in
//! and errors are those of [`McpHttpClient`].

use std::io;
use std::time::Duration;

use reqwest::header::ACCEPT;
use reqwest::{Response, Url};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value as JsonValue;

use crate::mcp_client::McpRemoteTransport;
use crate::mcp_http::{invalid_data, matching_sse_message, transport_error, McpHttpClient};
use crate::mcp_stdio::{
    JsonRpcId, JsonRpcRequest, JsonRpcResponse, McpInitializeParams, McpInitializeResult,
};
use crate::sse::{IncrementalSseParser, SseEvent};

const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to look for news on the stream before a request.
const ENDED_CHECK: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub(crate) struct McpSseClient {
    /// Sends the requests; its URL is the one the server named.
    http: McpHttpClient,
    stream: Response,
    parser: IncrementalSseParser,
    /// The start of a line whose end has not come yet.
    partial: Vec<u8>,
    ended: bool,
}

impl McpSseClient {
    pub(crate) async fn connect(
        server_name: &str,
        transport: &McpRemoteTransport,
    ) -> io::Result<Self> {
        let http = McpHttpClient::connect(server_name, transport).await?;
        let base = Url::parse(&transport.url)
            .map_err(|error| invalid_data(format!("the server's URL is not valid: {error}")))?;
        let open = async move {
            let response = http
                .client
                .get(base.clone())
                .headers(http.headers.clone())
                .header(ACCEPT, "text/event-stream")
                .send()
                .await
                .map_err(transport_error)?;
            let stream = http.check_status(response).await?;
            let mut client = Self {
                http,
                stream,
                parser: IncrementalSseParser::new(),
                partial: Vec::new(),
                ended: false,
            };
            loop {
                let events = client.next_events().await?;
                if let Some(event) = events
                    .iter()
                    .find(|event| event.event.as_deref() == Some("endpoint"))
                {
                    client.http.url = endpoint(&base, event.data.trim())?.into();
                    return Ok(client);
                }
            }
        };
        tokio::time::timeout(ENDPOINT_TIMEOUT, open)
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the server did not say where to send requests; is it an SSE server?",
                )
            })?
    }

    pub(crate) async fn initialize(
        &mut self,
        id: JsonRpcId,
        params: McpInitializeParams,
    ) -> io::Result<JsonRpcResponse<McpInitializeResult>> {
        let response = self.request(id, "initialize", Some(params)).await?;
        if response.result.is_some() {
            self.http.notify("notifications/initialized").await?;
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
        self.http.post(body).await?;
        loop {
            for event in self.next_events().await? {
                self.observe(&event).await?;
                if let Some(message) = matching_sse_message(&event.data, &id) {
                    return serde_json::from_value(message).map_err(invalid_data);
                }
            }
        }
    }

    /// Whether the server closed the stream while nothing was asked: a
    /// request sent now would never be answered. What came meanwhile is
    /// read past.
    pub(crate) async fn has_ended(&mut self) -> bool {
        while !self.ended {
            match tokio::time::timeout(ENDED_CHECK, self.next_events()).await {
                Ok(Ok(_)) => {}
                Ok(Err(_)) => self.ended = true,
                Err(_) => break,
            }
        }
        self.ended
    }

    /// Answers the server's own requests (`ping`, questions for the user)
    /// and passes on its notifications.
    async fn observe(&mut self, event: &SseEvent) -> io::Result<()> {
        let Ok(value) = serde_json::from_str::<JsonValue>(&event.data) else {
            return Ok(());
        };
        if let Some(answer) = crate::mcp_elicitation::respond(&self.http.server_name, &value).await
        {
            let body = serde_json::to_vec(&answer).map_err(invalid_data)?;
            self.http.post(body).await?;
        }
        crate::mcp_events::observe(&self.http.server_name, &value);
        Ok(())
    }

    /// The events of the next piece of the stream, often none.
    async fn next_events(&mut self) -> io::Result<Vec<SseEvent>> {
        let chunk = self.stream.chunk().await.map_err(transport_error)?;
        let Some(chunk) = chunk else {
            self.ended = true;
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the MCP server closed the event stream",
            ));
        };
        self.partial.extend_from_slice(&chunk);
        // Whole lines only, so a UTF-8 sequence is never split.
        let Some(end) = self.partial.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(Vec::new());
        };
        let complete: Vec<u8> = self.partial.drain(..=end).collect();
        Ok(self.parser.push_chunk(&String::from_utf8_lossy(&complete)))
    }
}

/// The address the server wants requests at. It must be on the same host:
/// the configured headers, and with them its tokens, go there.
fn endpoint(base: &Url, said: &str) -> io::Result<Url> {
    let url = base
        .join(said)
        .map_err(|error| invalid_data(format!("the server's endpoint is not valid: {error}")))?;
    if url.origin() != base.origin() {
        return Err(invalid_data(
            "the server wants its requests sent to another host; refused",
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use reqwest::Url;
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;

    use super::endpoint;
    use crate::config::{
        ConfigSource, McpRemoteServerConfig, McpServerConfig, ScopedMcpServerConfig,
    };
    use crate::mcp_stdio::McpServerManager;

    #[test]
    fn requests_stay_on_the_servers_host() {
        let base = Url::parse("https://tools.example/v1/sse").unwrap();
        let at = |said| endpoint(&base, said).map(|url| url.to_string());
        assert_eq!(
            at("/messages?id=1").unwrap(),
            "https://tools.example/messages?id=1"
        );
        assert_eq!(at("messages").unwrap(), "https://tools.example/v1/messages");
        assert!(at("https://elsewhere.example/messages").is_err());
        assert!(at("//elsewhere.example/messages").is_err());
        assert!(at("http://tools.example/messages").is_err());
    }

    async fn read_request(stream: &mut BufReader<TcpStream>) -> Option<(String, Value)> {
        let mut first = String::new();
        if stream.read_line(&mut first).await.ok()? == 0 {
            return None;
        }
        let mut length = 0;
        loop {
            let mut line = String::new();
            stream.read_line(&mut line).await.ok()?;
            if line.trim().is_empty() {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.ok()?;
        Some((first, serde_json::from_slice(&body).unwrap_or_default()))
    }

    /// An SSE server with one `echo` tool. Each stream ends after
    /// `calls` tool calls, as when a server restarts.
    async fn server(calls: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/sse", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut to_stream, mut closed) = mpsc::unbounded_channel::<Option<Value>>();
            closed.close();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let Some((first, body)) = read_request(&mut socket).await else {
                    continue;
                };
                if first.starts_with("GET /sse ") {
                    let (sender, mut events) = mpsc::unbounded_channel::<Option<Value>>();
                    to_stream = sender;
                    tokio::spawn(async move {
                        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n: hi\n\nevent: endpoint\ndata: /messages?s=1\n\n";
                        socket.get_mut().write_all(head.as_bytes()).await.unwrap();
                        while let Some(Some(message)) = events.recv().await {
                            let event = format!("event: message\ndata: {message}\n\n");
                            // In two pieces, cut inside a line.
                            let (a, b) = event.as_bytes().split_at(event.len() / 2);
                            socket.get_mut().write_all(a).await.unwrap();
                            socket.get_mut().flush().await.unwrap();
                            tokio::task::yield_now().await;
                            socket.get_mut().write_all(b).await.unwrap();
                        }
                    });
                    continue;
                }
                assert!(first.starts_with("POST /messages?s=1 "), "{first}");
                let id = body["id"].clone();
                let result = match body["method"].as_str().unwrap_or_default() {
                    "initialize" => json!({
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "old", "version": "1"},
                    }),
                    "tools/list" => json!({"tools": [
                        {"name": "echo", "inputSchema": {"type": "object"}},
                    ]}),
                    "tools/call" => json!({"content": [
                        {"type": "text", "text": body["params"]["arguments"]["text"]},
                    ]}),
                    _ => Value::Null,
                };
                let accepted =
                    b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                socket.get_mut().write_all(accepted).await.unwrap();
                if !result.is_null() {
                    to_stream
                        .send(Some(json!({"jsonrpc": "2.0", "id": id, "result": result})))
                        .unwrap();
                }
                if body["method"] == "tools/call" && calls == 1 {
                    to_stream.send(None).unwrap();
                }
            }
        });
        url
    }

    fn servers(url: String) -> BTreeMap<String, ScopedMcpServerConfig> {
        BTreeMap::from([(
            "old".to_string(),
            ScopedMcpServerConfig {
                required: false,
                scope: ConfigSource::Local,
                config: McpServerConfig::Sse(McpRemoteServerConfig {
                    url,
                    headers: BTreeMap::new(),
                    headers_helper: None,
                    oauth: None,
                }),
            },
        )])
    }

    #[tokio::test]
    async fn an_sse_servers_tools_can_be_called() {
        let mut manager = McpServerManager::from_servers(&servers(server(100).await));
        let tools = manager.discover_tools().await.expect("tools");
        assert_eq!(tools[0].qualified_name, "mcp__old__echo");
        for text in ["one", "zwölf"] {
            let answer = manager
                .call_tool("mcp__old__echo", Some(json!({ "text": text })))
                .await
                .expect("call");
            let result = serde_json::to_value(answer.result.unwrap()).unwrap();
            assert_eq!(result["content"][0]["text"], text);
        }
    }

    #[tokio::test]
    async fn a_closed_stream_is_opened_again_before_the_next_call() {
        let mut manager = McpServerManager::from_servers(&servers(server(1).await));
        manager.discover_tools().await.expect("tools");
        for text in ["one", "two"] {
            manager
                .call_tool("mcp__old__echo", Some(json!({ "text": text })))
                .await
                .expect("call");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}
