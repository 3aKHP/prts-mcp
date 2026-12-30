//! stdio transport: newline-delimited JSON-RPC on stdout, everything else on
//! stderr. No HTTP listener is ever created; EOF exits 0.

use std::future::Future;
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::protocol::dispatch::{self, ConnectionState};
use crate::tools::output::OutputChannel;
use crate::tools::{AppHandle, ToolEntry};

/// Bounded budget for writing `subscriptions/listen` graceful-close frames on
/// server-initiated shutdown so a stalled stdout peer cannot block SIGTERM.
const TEARDOWN_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

pub async fn run_stdio(
    app: AppHandle,
    tools: Vec<ToolEntry>,
    channel: OutputChannel,
    shutdown: impl Future<Output = ()>,
) -> i32 {
    crate::log_info(&format!(
        "PRTS-MCP stdio server {} connected (channel={})",
        crate::SERVER_VERSION,
        channel.as_str()
    ));

    let stdin = tokio::io::stdin();
    let reader = tokio::io::BufReader::new(stdin);
    let stdout = tokio::io::stdout();
    run_stdio_io(
        reader,
        stdout,
        app,
        tools,
        channel,
        shutdown,
        TEARDOWN_WRITE_TIMEOUT,
    )
    .await
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &serde_json::Value,
) -> std::io::Result<()> {
    let mut payload = serde_json::to_string(frame).unwrap_or_default();
    payload.push('\n');
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await
}

async fn drain_teardown<W: AsyncWrite + Unpin>(
    writer: &mut W,
    state: &mut ConnectionState,
    timeout: Duration,
) {
    let frames = state.teardown_stdio_subscriptions();
    if frames.is_empty() {
        return;
    }
    let _ = tokio::time::timeout(timeout, async {
        for frame in frames {
            if write_frame(writer, &frame).await.is_err() {
                break;
            }
        }
    })
    .await;
}

async fn run_stdio_io<R, W, F>(
    mut reader: R,
    mut writer: W,
    app: AppHandle,
    tools: Vec<ToolEntry>,
    channel: OutputChannel,
    shutdown: F,
    teardown_timeout: Duration,
) -> i32
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    F: Future<Output = ()>,
{
    let mut state = ConnectionState::default();
    tokio::pin!(shutdown);

    loop {
        let mut line = String::new();
        let n = tokio::select! {
            biased;
            () = &mut shutdown => {
                // Graceful server-initiated shutdown: complete active stdio
                // subscriptions within a bounded write budget (SDK 2.0.0 teardownAll).
                drain_teardown(&mut writer, &mut state, teardown_timeout).await;
                return 0;
            }
            read = reader.read_line(&mut line) => read,
        };
        match n {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(err) => {
                crate::log_err(&format!("stdio read failed: {err}"));
                return 1;
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            // The oracle emits nothing for an unparseable line.
            continue;
        };
        if !message.is_object() {
            continue;
        }
        let response = tokio::select! {
            biased;
            () = &mut shutdown => {
                drain_teardown(&mut writer, &mut state, teardown_timeout).await;
                return 0;
            }
            resp = dispatch::handle_stdio_message(&mut state, &message, channel, &app, &tools) => resp,
        };
        if let Some(response) = response {
            let mut interrupted_deadline = None;
            {
                let write_fut = write_frame(&mut writer, &response);
                tokio::pin!(write_fut);
                let interrupted = tokio::select! {
                    biased;
                    () = &mut shutdown => true,
                    res = &mut write_fut => {
                        if res.is_err() {
                            return 1;
                        }
                        false
                    }
                };
                if interrupted {
                    let deadline = tokio::time::Instant::now() + teardown_timeout;
                    if matches!(
                        tokio::time::timeout_at(deadline, write_fut).await,
                        Ok(Ok(()))
                    ) {
                        interrupted_deadline = Some(deadline);
                    } else {
                        return 0;
                    }
                }
            }
            if let Some(deadline) = interrupted_deadline {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                drain_teardown(&mut writer, &mut state, remaining).await;
                return 0;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[tokio::test]
    async fn graceful_shutdown_completes_active_stdio_subscriptions() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let (mut client_in, server_in) = tokio::io::duplex(4096);
        let (server_out, mut client_out) = tokio::io::duplex(4096);
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(run_stdio_io(
            tokio::io::BufReader::new(server_in),
            server_out,
            app,
            Vec::new(),
            OutputChannel::Content,
            async move {
                let _ = shutdown_rx.await;
            },
            Duration::from_secs(2),
        ));

        let listen = json!({
            "jsonrpc": "2.0",
            "id": "sub-shutdown",
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                },
                "notifications": { "toolsListChanged": true }
            }
        });
        client_in
            .write_all(format!("{listen}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();

        let mut reader = tokio::io::BufReader::new(&mut client_out);
        let mut ack_line = String::new();
        reader.read_line(&mut ack_line).await.unwrap();
        let ack: Value = serde_json::from_str(&ack_line).unwrap();
        assert_eq!(ack["method"], "notifications/subscriptions/acknowledged");

        // Trigger server-initiated graceful shutdown while stdin is still open.
        shutdown_tx.send(()).unwrap();
        let mut close_line = String::new();
        reader.read_line(&mut close_line).await.unwrap();
        let close: Value = serde_json::from_str(&close_line).unwrap();
        assert_eq!(close["id"], "sub-shutdown");
        assert_eq!(close["result"]["resultType"], "complete");
        assert_eq!(
            close["result"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
            "sub-shutdown"
        );
        assert_eq!(server.await.unwrap(), 0);
    }

    #[tokio::test]
    async fn shutdown_interrupts_slow_dispatch_and_bounds_backpressured_writes() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let (mut client_in, server_in) = tokio::io::duplex(4096);
        // Tiny stdout buffer (16 bytes) that is never drained by the client
        // simulates a stalled peer exerting backpressure during shutdown.
        let (server_out, _stalled_client_out) = tokio::io::duplex(16);
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let slow_tools = vec![ToolEntry {
            name: "hang",
            declaration: json!({}),
            dispatch: |_, _| {
                Box::pin(async { std::future::pending::<crate::tools::DispatchResult>().await })
            },
        }];

        let server = tokio::spawn(run_stdio_io(
            tokio::io::BufReader::new(server_in),
            server_out,
            app,
            slow_tools,
            OutputChannel::Content,
            async move {
                let _ = shutdown_rx.await;
            },
            Duration::from_millis(50),
        ));

        let call = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                },
                "name": "hang",
                "arguments": {}
            }
        });
        client_in
            .write_all(format!("{call}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        shutdown_tx.send(()).unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("shutdown must interrupt slow dispatch and stalled stdout")
            .unwrap();
        assert_eq!(exit, 0);
    }

    #[tokio::test]
    async fn shutdown_bounds_permanently_backpressured_stdout_write() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let (mut client_in, server_in) = tokio::io::duplex(4096);
        // Tiny stdout pipe whose peer never reads, guaranteeing write_frame
        // blocks permanently until teardown_timeout fires on shutdown.
        let (server_out, _undrained_client_out) = tokio::io::duplex(64);
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let large_tools = vec![ToolEntry {
            name: "big",
            declaration: json!({
                "name": "big",
                "description": "x".repeat(2048),
                "inputSchema": { "type": "object", "properties": {} }
            }),
            dispatch: |_, _| unreachable!(),
        }];

        let server = tokio::spawn(run_stdio_io(
            tokio::io::BufReader::new(server_in),
            server_out,
            app,
            large_tools,
            OutputChannel::Content,
            async move {
                let _ = shutdown_rx.await;
            },
            Duration::from_millis(50),
        ));

        let list_req = json!({
            "jsonrpc": "2.0",
            "id": "stalled-write",
            "method": "tools/list",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        });
        client_in
            .write_all(format!("{list_req}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();
        // Give the server time to dispatch tools/list and stall in write_frame.
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !server.is_finished(),
            "server should be blocked writing the oversized response to the undrained pipe"
        );

        shutdown_tx.send(()).unwrap();
        let exit = tokio::time::timeout(Duration::from_millis(500), server)
            .await
            .expect("shutdown must bound permanently backpressured stdout writes")
            .unwrap();
        assert_eq!(exit, 0);
    }

    #[tokio::test]
    async fn shutdown_during_pending_write_completes_response_and_subscription_teardown() {
        let app = AppHandle::from_config(&crate::config::RuntimeConfig::from_lookup(|_| None));
        let (mut client_in, server_in) = tokio::io::duplex(4096);
        // Small stdout buffer so a large tools/list response blocks inside
        // write_frame until the peer starts draining.
        let (server_out, mut client_out) = tokio::io::duplex(256);
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let large_tools = vec![ToolEntry {
            name: "big",
            declaration: json!({
                "name": "big",
                "description": "x".repeat(1024),
                "inputSchema": { "type": "object", "properties": {} }
            }),
            dispatch: |_, _| unreachable!(),
        }];

        let server = tokio::spawn(run_stdio_io(
            tokio::io::BufReader::new(server_in),
            server_out,
            app,
            large_tools,
            OutputChannel::Content,
            async move {
                let _ = shutdown_rx.await;
            },
            Duration::from_secs(2),
        ));

        let listen = json!({
            "jsonrpc": "2.0",
            "id": "sub-pending-write",
            "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                },
                "notifications": { "toolsListChanged": true }
            }
        });
        client_in
            .write_all(format!("{listen}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();

        let mut reader = tokio::io::BufReader::new(&mut client_out);
        let mut ack_line = String::new();
        reader.read_line(&mut ack_line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&ack_line).unwrap()["method"],
            "notifications/subscriptions/acknowledged"
        );

        // Request the large tools/list without draining yet so write_frame parks.
        let list = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/list",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        });
        client_in
            .write_all(format!("{list}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Fire shutdown while write_frame is blocked, then drain as a healthy peer.
        shutdown_tx.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        let mut list_line = String::new();
        reader.read_line(&mut list_line).await.unwrap();
        let list_resp: Value = serde_json::from_str(&list_line).unwrap();
        assert_eq!(list_resp["id"], 7);
        assert!(list_resp["result"]["tools"].is_array());

        let mut close_line = String::new();
        reader.read_line(&mut close_line).await.unwrap();
        let close: Value = serde_json::from_str(&close_line).unwrap();
        assert_eq!(close["id"], "sub-pending-write");
        assert_eq!(close["result"]["resultType"], "complete");
        assert_eq!(server.await.unwrap(), 0);
    }
}
