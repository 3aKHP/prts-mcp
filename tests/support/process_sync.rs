//! Shared release mirror, activation and shutdown contracts for both storage backends.
#[path = "process.rs"]
mod process;
#[path = "signing.rs"]
mod signing;
use process::{
    drain_stderr, free_port, wait_health, wait_stderr_contains, wait_with_timeout, ChildGuard,
};
use signing::EphemeralSigner;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const TAG: &str = "data-26-10-10-00-00-00_cafe01";
pub const VID: &str = "26-10-10-00-00-00_cafe01";
pub const SOURCE_REPO: &str = "fixture/process-sync";

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

impl Drop for Mirror {
    fn drop(&mut self) {
        self.release();
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        // Wake accept so the worker drops its listener and fixture bytes.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// A local ghproxy-style mirror: requests arrive as
/// `GET http://127.0.0.1:<port>/<original-url>` (mirror prefix + full URL).
/// Mirror state: hit counter plus a gate that holds the FIRST discovery
/// response until the test has observed the missing-data state.
pub struct Mirror {
    stop: Arc<std::sync::atomic::AtomicBool>,
    pub port: u16,
    pub requests: Arc<std::sync::Mutex<Vec<String>>>,
    hits: Arc<std::sync::atomic::AtomicUsize>,
    gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Mirror {
    pub fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Let the held discovery response through.
    pub fn release(&self) {
        let (held, condvar) = &*self.gate;
        let mut held = held.lock().unwrap();
        *held = false;
        condvar.notify_all();
    }
}

fn start_mirror(assets: Vec<(String, Vec<u8>)>) -> Mirror {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let assets = Arc::new(assets);
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new()));
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("mirror bind");
    let port = listener.local_addr().expect("addr").port();
    let requests_for_threads = Arc::clone(&requests);
    let hits_for_threads = Arc::clone(&hits);
    let gate_for_threads = Arc::clone(&gate);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopping = stop.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            if stopping.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let requests = Arc::clone(&requests_for_threads);
            let assets = Arc::clone(&assets);
            let hits = Arc::clone(&hits_for_threads);
            let gate = Arc::clone(&gate_for_threads);
            std::thread::spawn(move || handle(stream, assets, hits, gate, requests));
        }
    });
    Mirror {
        stop,
        port,
        hits,
        gate,
        requests,
    }
}

fn handle(
    mut stream: TcpStream,
    assets: Arc<Vec<(String, Vec<u8>)>>,
    hits: Arc<std::sync::atomic::AtomicUsize>,
    gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    requests: Arc<std::sync::Mutex<Vec<String>>>,
) {
    let mut buffer = [0u8; 8192];
    let mut read = 0;
    loop {
        match stream.read(&mut buffer[read..]) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                read += n;
                if buffer[..read].windows(4).any(|w| w == b"\r\n\r\n") || read == buffer.len() {
                    break;
                }
            }
        }
    }
    let head = String::from_utf8_lossy(&buffer[..read]).to_string();
    let path = head
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    requests.lock().unwrap().push(path.clone());

    let (status, content_type, body) = if path.contains("api.github.com") {
        // First discovery is held until the test releases the gate, so the
        // missing-data state is observable before activation.
        let (held, condvar) = &*gate;
        let mut held = held.lock().unwrap();
        while *held {
            let (guard, timeout) = condvar
                .wait_timeout(held, Duration::from_secs(120))
                .unwrap();
            held = guard;
            if timeout.timed_out() {
                break;
            }
        }
        let downloads: Vec<Value> = assets
            .iter()
            .map(|(name, _)| {
                json!({
                    "name": name,
                    "browser_download_url": format!(
                        "https://github.com/{SOURCE_REPO}/releases/download/{TAG}/{name}"
                    ),
                })
            })
            .collect();
        (
            "200 OK",
            "application/json",
            json!([{
                "tag_name": TAG,
                "created_at": "2026-10-10T00:00:00Z",
                "assets": downloads,
            }])
            .to_string(),
        )
    } else if path.ends_with("manifest.json.sig") {
        match assets.iter().find(|(name, _)| name == "manifest.json.sig") {
            Some((_, bytes)) => (
                "200 OK",
                "text/plain",
                String::from_utf8(bytes.clone()).unwrap(),
            ),
            None => ("404 Not Found", "text/plain", "missing".to_string()),
        }
    } else if path.ends_with("manifest.json") {
        (
            "200 OK",
            "application/json",
            String::from_utf8(
                assets
                    .iter()
                    .find(|(name, _)| name == "manifest.json")
                    .unwrap()
                    .1
                    .clone(),
            )
            .unwrap(),
        )
    } else if let Some((_, bytes)) = assets
        .iter()
        .find(|(name, _)| path.ends_with(name.as_str()))
    {
        // Binary asset — serve raw bytes.
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            bytes.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.write_all(bytes);
        let _ = stream.flush();
        return;
    } else {
        ("404 Not Found", "text/plain", "missing".to_string())
    };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Isolated env: XDG data root under a temp dir, direct GitHub unreachable
/// (dead proxy), mirror reachable, signed custom source with ephemeral pubkey,
/// auto-sync startup-only.
fn sync_env(
    port: u16,
    mirror_port: u16,
    xdg: &std::path::Path,
    pubkey: &str,
) -> Vec<(String, String)> {
    vec![
        ("PORT".to_string(), port.to_string()),
        ("HOST".to_string(), "127.0.0.1".to_string()),
        (
            "XDG_DATA_HOME".to_string(),
            xdg.to_string_lossy().into_owned(),
        ),
        ("PRTS_DATA_SOURCE_REPO".to_string(), SOURCE_REPO.to_string()),
        ("PRTS_DATA_SOURCE_PUBKEY".to_string(), pubkey.to_string()),
        (
            "GITHUB_MIRRORS".to_string(),
            format!("http://127.0.0.1:{mirror_port}"),
        ),
        // Port 9 (discard) refuses connections instantly: the direct
        // candidates fail and the cascade reaches the local mirror.
        ("HTTPS_PROXY".to_string(), "http://127.0.0.1:9".to_string()),
        ("IMAGES_ENABLED".to_string(), "true".to_string()),
        (
            "PRTS_AUTO_SYNC_INTERVAL_SECONDS".to_string(),
            "0".to_string(),
        ),
    ]
}

pub struct Volume(pub std::path::PathBuf);
impl Drop for Volume {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn xdg_root() -> Volume {
    let dir = std::env::temp_dir().join(format!("prts-sync-proc-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Volume(dir)
}

fn spawn_binary(backend: &str, args: &[&str], env: &[(String, String)]) -> ChildGuard {
    let bin = env!("CARGO_BIN_EXE_prts-mcp-rust");
    ChildGuard(
        Command::new(bin)
            .args(args)
            .env_clear()
            .env("PRTS_DATA_BACKEND", backend)
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .envs(env.iter().cloned())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn binary"),
    )
}

async fn post(origin: &str, body: Value, session: Option<&str>) -> (u16, Option<String>, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("{origin}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&body);
    if let Some(sid) = session {
        request = request.header("mcp-session-id", sid);
    }
    let res = request.send().await.expect("post");
    let sid = res
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let status = res.status().as_u16();
    let text = res.text().await.expect("body");
    let body = if let Some(rest) = text.strip_prefix("event: message\ndata: ") {
        serde_json::from_str(rest.trim_end()).unwrap_or(Value::Null)
    } else {
        serde_json::from_str(&text).unwrap_or(Value::Null)
    };
    (status, sid, body)
}

fn init_body(id: i64) -> Value {
    json!({
        "jsonrpc": "2.0", "method": "initialize", "id": id,
        "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"} }
    })
}

pub struct RunningSync {
    _child: ChildGuard,
    pub volume: Volume,
    pub mirror: Mirror,
}

/// docs/07 P2: "缺数据→后台出现数据不重启可读" — the service starts with no
/// data, answers the missing-data wording, and serves real listings once the
/// background activation lands — same process, no restart.
pub async fn activate(backend: &str, mut assets: Vec<(String, Vec<u8>)>) -> RunningSync {
    let signer = EphemeralSigner::generate(0xFEED_0000_0000_0001);
    if !assets.iter().any(|(name, _)| name == "manifest.json.sig") {
        if let Some((_, manifest_bytes)) = assets.iter().find(|(name, _)| name == "manifest.json") {
            let sig = signer.sign(manifest_bytes, TAG, "manifest.json");
            assets.push(("manifest.json.sig".into(), sig));
        }
    }
    let mirror = start_mirror(assets);
    let port = free_port();
    let volume = xdg_root();
    let mut child = spawn_binary(
        backend,
        &["--transport", "http"],
        &sync_env(port, mirror.port, &volume.0, &signer.minisign_pubkey),
    );
    let stderr_log = drain_stderr(&mut child.0);
    let origin = format!("http://127.0.0.1:{port}");
    wait_health(&origin).await;

    // No data yet: the oracle's missing-data wording, listing the sync target.
    let (status, sid, _) = post(&origin, init_body(1), None).await;
    assert_eq!(status, 200);
    let sid = sid.expect("session id");
    post(
        &origin,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        Some(&sid),
    )
    .await;
    let (status, _, body) = post(
        &origin,
        json!({"jsonrpc":"2.0","method":"tools/call","id":2,"params":{"name":"list_stages","arguments":{}}}),
        Some(&sid),
    )
    .await;
    assert_eq!(status, 200);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("关卡数据暂不可用。"),
        "missing-data wording first, got: {text}"
    );
    assert!(text.contains("（当前同步目标路径："));
    // Plain text result (matches the TS golden: no isError for the
    // missing-data wording).
    assert!(body["result"]["isError"].is_null());
    assert!(body["result"]["structuredContent"].is_null());

    // Missing state observed — let the held discovery through.
    mirror.release();

    // Background sync lands; poll until the tool serves real data.
    let golden_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/contracts/cases/golden/stage.list.default.json"
    );
    let golden: Value = serde_json::from_str(&std::fs::read_to_string(golden_path).unwrap())
        .expect("golden parses");
    let expected = &golden["expected"]["body"]["result"];
    // The default channel is content (same as the golden case), so the
    // landing signal is the listing text rather than structuredContent.
    let deadline = Instant::now() + Duration::from_secs(90);
    let served;
    loop {
        let (_, _, body) = post(
            &origin,
            json!({"jsonrpc":"2.0","method":"tools/call","id":3,"params":{"name":"list_stages","arguments":{}}}),
            Some(&sid),
        )
        .await;
        let text = body["result"]["content"][0]["text"].as_str().unwrap_or("");
        if text.starts_with("# 关卡列表") {
            served = body["result"].clone();
            break;
        }
        assert!(
            Instant::now() < deadline,
            "sync did not land in 90s; mirror hits={}; child stderr: {}",
            mirror.hits(),
            stderr_log.lock().unwrap().clone()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    // Byte-identical to the golden recorded against the same fixture tables.
    assert_eq!(served["content"], expected["content"]);
    assert_eq!(served["isError"], expected["isError"]);
    assert!(served["structuredContent"].is_null());

    wait_health(&origin).await;
    RunningSync {
        _child: child,
        volume,
        mirror,
    }
}

/// docs/05 "传输与调度": retries and timers must not keep the process alive
/// after stdio closes — the exit is prompt with retry chains still armed.
pub fn assert_stdio_exit(backend: &str, retry_message: &str) {
    let volume = xdg_root();
    let mut guard = spawn_binary(
        backend,
        &["--transport", "stdio"],
        &[
            (
                "XDG_DATA_HOME".to_string(),
                volume.0.to_string_lossy().into_owned(),
            ),
            // No mirror, direct unreachable: sync fails no_data and arms the
            // 30s dense retry before we close stdin.
            ("HTTPS_PROXY".to_string(), "http://127.0.0.1:9".to_string()),
            ("IMAGES_ENABLED".to_string(), "true".to_string()),
        ],
    );
    let child = &mut guard.0;
    // Legacy initialize handshake.
    let init = serde_json::to_string(&init_body(1)).unwrap();
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(format!("{init}\n").as_bytes())
        .unwrap();
    wait_stderr_contains(child, retry_message, Duration::from_secs(10));
    child.stdin.take();
    let status =
        wait_with_timeout(child, Duration::from_secs(10)).expect("stdio exit blocked on retries");
    assert_eq!(status.code(), Some(0), "clean exit code");
}
