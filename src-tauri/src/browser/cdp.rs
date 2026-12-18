//! A Chrome DevTools Protocol client.
//!
//! # WHY THIS EXISTS
//!
//! The browser used to be a scraper: Orion fetched the page over HTTP
//! and read the HTML with string matching. That is not a browser. It
//! cannot run JavaScript, so it never sees the page the user sees; it
//! cannot act on anything, so every "click" was a no-op; and when the
//! HTML did not contain something recognisable, the old code invented
//! a node from whatever text was inside an `<article>` tag.
//!
//! This speaks CDP to a real browser process instead: the same protocol
//! the browser's own DevTools uses.
//!
//! # THE CONNECTION
//!
//! CDP is a WebSocket protocol. The DevTools endpoint is on the
//! loopback interface, so the WebSocket client does not need TLS.

use std::collections::HashMap;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::error::{OrionError, Result};

/// A connection to one DevTools target.
pub struct CdpConnection {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
    /// The events seen while waiting for a reply, keyed by method.
    events: HashMap<String, Vec<Value>>,
}

impl CdpConnection {
    /// Connect to a DevTools WebSocket endpoint.
    pub async fn connect(url: &str) -> Result<Self> {
        let (socket, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| OrionError::Engine(format!("Could not reach the browser: {e}")))?;
        Ok(Self {
            socket,
            next_id: 0,
            events: HashMap::new(),
        })
    }

    /// Send a command and wait for its reply.
    ///
    /// Events that arrive in the meantime are kept, so a caller that
    /// waits for an event can find it afterwards.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({
            "id": id,
            "method": method,
            "params": params,
        });

        self.socket
            .send(Message::Text(message.to_string().into()))
            .await
            .map_err(|e| OrionError::Engine(format!("The browser connection broke: {e}")))?;

        loop {
            let reply = self.read_message().await?;
            let Some(reply) = reply else {
                continue;
            };
            if reply.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = reply.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("the browser refused the command");
                return Err(OrionError::Engine(format!(
                    "The browser refused '{method}': {message}"
                )));
            }
            return Ok(reply.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Send a command and wait for a particular event.
    ///
    /// The event may arrive before the command's reply — `Page.navigate`
    /// is the usual case — so both are watched for.
    pub async fn call_and_wait(
        &mut self,
        method: &str,
        params: Value,
        event: &str,
    ) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({
            "id": id,
            "method": method,
            "params": params,
        });

        self.socket
            .send(Message::Text(message.to_string().into()))
            .await
            .map_err(|e| OrionError::Engine(format!("The browser connection broke: {e}")))?;

        loop {
            if let Some(found) = self.events.remove(event).and_then(|mut v| {
                if v.is_empty() {
                    None
                } else {
                    Some(v.remove(0))
                }
            }) {
                return Ok(found);
            }
            let reply = self.read_message().await?;
            let Some(reply) = reply else {
                continue;
            };
            if reply.get("method").and_then(Value::as_str) == Some(event) {
                return Ok(reply.get("params").cloned().unwrap_or(Value::Null));
            }
            if reply.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = reply.get("error") {
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("the browser refused the command");
                    return Err(OrionError::Engine(format!(
                        "The browser refused '{method}': {message}"
                    )));
                }
                return Ok(reply.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    /// Read one message from the browser.
    ///
    /// Returns `None` for anything that is not a protocol message, and
    /// records events for later.
    async fn read_message(&mut self) -> Result<Option<Value>> {
        loop {
            let message = self.socket.next().await;
            let Some(message) = message else {
                return Err(OrionError::Engine(
                    "The browser closed the connection.".to_string(),
                ));
            };
            let message = match message {
                Ok(message) => message,
                Err(e) => {
                    return Err(OrionError::Engine(format!(
                        "The browser connection broke: {e}"
                    )))
                }
            };
            match message {
                Message::Text(text) => {
                    let Ok(value) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if let Some(method) = value.get("method").and_then(Value::as_str) {
                        if value.get("id").is_none() {
                            self.events
                                .entry(method.to_string())
                                .or_default()
                                .push(value.get("params").cloned().unwrap_or(Value::Null));
                        }
                    }
                    return Ok(Some(value));
                }
                Message::Close(_) => {
                    return Err(OrionError::Engine(
                        "The browser closed the connection.".to_string(),
                    ))
                }
                _ => continue,
            }
        }
    }
}
