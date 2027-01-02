//! Shared child lifetime and readiness checks for process-level tests.
use std::{
    io::Read,
    net::TcpListener,
    process::{Child, ExitStatus},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub struct ChildGuard(pub Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("free port");
    listener.local_addr().expect("addr").port()
}

/// std has no stable wait_timeout — poll try_wait.
pub fn wait_with_timeout(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().expect("child alive") {
            return Some(status);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Drain a child's stderr into a buffer (a full pipe would block the child).
pub fn drain_stderr(child: &mut Child) -> Arc<Mutex<String>> {
    let stderr = child.stderr.take().expect("stderr piped");
    let buffer = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&buffer);
    std::thread::spawn(move || {
        let mut stderr = stderr;
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => sink
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&chunk[..n])),
            }
        }
    });
    buffer
}

pub fn wait_stderr_contains(child: &mut Child, needle: &str, limit: Duration) -> String {
    let collected = drain_stderr(child);
    let deadline = Instant::now() + limit;
    loop {
        {
            let text = collected.lock().unwrap();
            if text.contains(needle) {
                return text.clone();
            }
            assert!(
                child.try_wait().expect("child status").is_none() && Instant::now() < deadline,
                "did not see {needle:?}: {text}"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub async fn wait_health(origin: &str) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(res) = client.get(format!("{origin}/health")).send().await {
            if res.status().is_success() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("server did not come up at {origin}");
}
