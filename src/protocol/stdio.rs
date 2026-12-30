//! stdio transport: newline-delimited JSON-RPC on stdout, everything else on
//! stderr. No HTTP listener is ever created; EOF exits 0.

use std::future::Future;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::protocol::dispatch::{self, ConnectionState};
use crate::tools::output::OutputChannel;
use crate::tools::{AppHandle, ToolEntry};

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
    run_stdio_io(reader, stdout, app, tools, channel, shutdown).await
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

async fn run_stdio_io<R, W, F>(
    mut reader: R,
    mut writer: W,
    app: AppHandle,
    tools: Vec<ToolEntry>,
    channel: OutputChannel,
    shutdown: F,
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
                // subscriptions before closing stdout (SDK 2.0.0 teardownAll).
                for frame in state.teardown_stdio_subscriptions() {
                    if write_frame(&mut writer, &frame).await.is_err() {
                        return 1;
                    }
                }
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
        if let Some(response) =
            dispatch::handle_stdio_message(&mut state, &message, channel, &app, &tools).await
        {
            if write_frame(&mut writer, &response).await.is_err() {
                return 1;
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
}
