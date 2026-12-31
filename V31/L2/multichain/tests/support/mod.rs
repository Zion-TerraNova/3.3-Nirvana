//! Sdílené testovací helpery pro `zion-multichain`.
//!
//! Soubor v podadresáři `tests/` není samostatný test target — testy ho
//! načítají přes `mod support;`. Nahrazuje potřebu psát `TcpListener` +
//! HTTP parsování v každém integračním testu zvlášť.

#![allow(dead_code)] // ne každý test používá všechny helpery

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Minimalistický JSON-RPC server pro testy.
///
/// Odpovídá na každý request pomocí `handler(method, params) -> Value`
/// (`Value::Null` = JSON-RPC `result: null`), a **nahrává všechny requesty**
/// tak, jak přišly. Single request per connection — klienti v testech
/// (ethers, alloy) nebatchují.
pub struct MockRpc {
    url: String,
    calls: Arc<Mutex<Vec<Value>>>,
}

impl MockRpc {
    /// Nahrané requesty ve tvaru `{"method": ..., "params": [...]}`.
    pub fn recorded(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }

    /// Jen jména metod v pořadí, v jakém přišla — pro rychlé assertiony.
    pub fn methods(&self) -> Vec<String> {
        self.recorded()
            .iter()
            .map(|c| c["method"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Clone for MockRpc {
    fn clone(&self) -> Self {
        Self {
            url: self.url.clone(),
            calls: Arc::clone(&self.calls),
        }
    }
}

/// Spustí mock server na náhodném portu a vrátí handle.
pub async fn spawn_rpc<F>(handler: F) -> MockRpc
where
    F: Fn(&str, &Value) -> Value + Send + Sync + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_bg = Arc::clone(&calls);
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let calls = Arc::clone(&calls_bg);
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let Some(body) = read_http_body(&mut socket).await else {
                    return;
                };
                let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);

                let method = req["method"].as_str().unwrap_or("").to_string();
                let params = req.get("params").cloned().unwrap_or(json!([]));
                calls.lock().unwrap().push(json!({
                    "method": method,
                    "params": params,
                }));

                let response = json!({
                    "jsonrpc": "2.0",
                    "id": req.get("id").cloned().unwrap_or(json!(1)),
                    "result": handler(&method, &params),
                })
                .to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    response.len(),
                    response
                );
                let _ = socket.write_all(http.as_bytes()).await;
            });
        }
    });

    MockRpc {
        url: format!("http://127.0.0.1:{port}"),
        calls,
    }
}

/// Přečte HTTP request a vrátí tělo (Content-Length aware).
async fn read_http_body(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf);
        let Some(head_end) = text.find("\r\n\r\n") else {
            continue;
        };
        let content_len: usize = text[..head_end]
            .lines()
            .find_map(|l| {
                l.trim()
                    .to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse().ok())
            })
            .unwrap_or(0);
        if buf.len() >= head_end + 4 + content_len {
            return Some(
                String::from_utf8_lossy(&buf)
                    .split("\r\n\r\n")
                    .nth(1)
                    .unwrap_or("")
                    .to_string(),
            );
        }
    }
}
