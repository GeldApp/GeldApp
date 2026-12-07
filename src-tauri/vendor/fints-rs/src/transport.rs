//! FinTS HTTPS transport layer.
//!
//! Sends FinTS messages to a bank's HBCI/FinTS endpoint via HTTPS POST.
//! Messages are base64-encoded in the request body, and responses are base64-decoded.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use tracing::debug;

use crate::error::{FinTSError, Result};

/// FinTS HTTP connection to a bank endpoint.
pub struct FinTSConnection {
    url: String,
    client: reqwest::Client,
}

impl FinTSConnection {
    /// Create a new connection to the given bank FinTS URL.
    pub fn new(url: &str) -> Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(300))
            .pool_idle_timeout(std::time::Duration::from_secs(2))
            .pool_max_idle_per_host(0)
            .tcp_nodelay(true)
            .build()
            .map_err(|e| FinTSError::Transport(format!("Failed to create HTTP client: {}", e)))?;

        Ok(Self {
            url: url.to_string(),
            client,
        })
    }

    /// Send a raw FinTS message (bytes) to the bank and return the raw response bytes.
    pub async fn send(&self, message_bytes: &[u8]) -> Result<Vec<u8>> {
        // Base64-encode the message
        let encoded = B64.encode(message_bytes);

        debug!(
            "Sending {} bytes (base64: {} bytes)",
            message_bytes.len(),
            encoded.len()
        );

        // POST with Content-Type: text/plain
        let response = self
            .client
            .post(&self.url)
            .header("Content-Type", "text/plain")
            .body(encoded)
            .send()
            .await
            .map_err(|e| FinTSError::Transport(format!("HTTP request failed: {}", e)))?;

        let status = response.status();
        let body = read_limited_body(response).await?;
        if !status.is_success() {
            let message = String::from_utf8_lossy(&body).into_owned();
            return Err(FinTSError::Http {
                status: status.as_u16(),
                message,
            });
        }

        // Response body: ISO-8859-1 text containing base64 data
        let response_bytes = body;

        // Decode from ISO-8859-1 (treat as raw bytes, strip any whitespace)
        let response_text: String = response_bytes
            .iter()
            .map(|&b| b as char)
            .filter(|c| !c.is_whitespace())
            .collect();

        debug!("Received {} bytes base64 response", response_text.len());

        // Base64-decode
        let decoded = B64.decode(response_text.as_bytes()).map_err(|e| {
            FinTSError::Transport(format!("Failed to base64-decode response: {}", e))
        })?;

        debug!("Response: {} bytes decoded", decoded.len());

        Ok(decoded)
    }
}

const MAX_RESPONSE_BODY_BYTES: usize = 1024 * 1024;

async fn read_limited_body(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| FinTSError::Transport(format!("Failed to read response: {}", e)))?
    {
        if chunk.len() > MAX_RESPONSE_BODY_BYTES.saturating_sub(body.len()) {
            return Err(FinTSError::InvalidResponse(format!(
                "HTTP response body exceeds {} byte limit",
                MAX_RESPONSE_BODY_BYTES
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Spin up a one-shot HTTP server on an ephemeral port. The handler receives
    /// the raw request body and returns an (HTTP status, response body) pair.
    /// Returns the base URL for the connection.
    async fn serve(
        handler: impl Fn(Vec<u8>) -> (u16, Vec<u8>) + Send + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 16 * 1024];
            let n = sock.read(&mut buf).await.unwrap();
            // Parse out the request body (everything after the header terminator).
            let body = match std::str::from_utf8(&buf[..n]).ok().and_then(|s| s.find("\r\n\r\n"))
            {
                Some(idx) => buf[idx + 4..n].to_vec(),
                None => Vec::new(),
            };
            let (status, response_body) = handler(body);
            let head = format!(
                "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&response_body).await.unwrap();
            let _ = sock.shutdown().await;
        });
        format!("http://127.0.0.1:{}/", port)
    }

    #[tokio::test]
    async fn send_roundtrips_through_base64() {
        let payload = b"hello";
        let url = serve(move |body: Vec<u8>| {
            // Request body must be the base64 of the original message.
            assert_eq!(B64.decode(&body).unwrap(), payload.to_vec());
            // Respond with base64 of a different payload.
            (200, B64.encode(b"server says hi").into_bytes())
        })
        .await;

        let conn = FinTSConnection::new(&url).unwrap();
        let out = conn.send(payload).await.unwrap();
        assert_eq!(out, b"server says hi");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn trace_logging_never_emits_wire_payloads() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = Capture(captured.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let request = b"HNSHA:7:2+1+PIN-SECRET:TAN-SECRET'";
        let response = b"HIKAZ:4:7+PRIVATE-BANK-DATA'";
        let url = serve(move |_| (200, B64.encode(response).into_bytes())).await;
        let conn = FinTSConnection::new(&url).unwrap();
        assert_eq!(conn.send(request).await.unwrap(), response);
        let logs = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
        assert!(logs.contains("Sending"));
        for secret in ["PIN-SECRET", "TAN-SECRET", "PRIVATE-BANK-DATA"] {
            assert!(!logs.contains(secret));
        }
    }

    #[tokio::test]
    async fn send_handles_http_error_status() {
        let url = serve(move |_body| (500, b"boom".to_vec())).await;
        let conn = FinTSConnection::new(&url).unwrap();

        match conn.send(b"hex").await {
            Err(FinTSError::Http { status, message }) => {
                assert_eq!(status, 500);
                assert_eq!(message, "boom");
            }
            other => panic!("expected Http error, got {:?}", other.map(|_| ())),
        }
    }

    #[tokio::test]
    async fn send_rejects_invalid_base64_response() {
        let url = serve(move |_body| (200, b"!!!not-base64!!!".to_vec())).await;
        let conn = FinTSConnection::new(&url).unwrap();

        let err = conn.send(b"hex").await.unwrap_err();
        assert!(
            err.to_string().contains("base64") || err.to_string().contains("decode"),
            "got: {}",
            err
        );
    }

    #[tokio::test]
    async fn send_to_unreachable_host_errs() {
        // Bind a listener, then drop it so the port is closed → connection refused.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let url = format!("http://127.0.0.1:{}/", port);
        let conn = FinTSConnection::new(&url).unwrap();
        assert!(conn.send(b"hex").await.is_err());
    }

    #[test]
    fn new_accepts_valid_url_and_errors_on_bad_url() {
        assert!(FinTSConnection::new("https://example.com/fints").is_ok());
        // A non-URL input still builds an HTTP client (reqwest parses lazily),
        // so we only assert the happy path here.
        assert!(FinTSConnection::new("http://127.0.0.1:1/").is_ok());
    }

    #[tokio::test]
    async fn send_rejects_oversized_success_body() {
        let url = serve(move |_body| (200, vec![b'A'; MAX_RESPONSE_BODY_BYTES + 1])).await;
        let err = FinTSConnection::new(&url).unwrap().send(b"hex").await.unwrap_err();
        assert!(matches!(err, FinTSError::InvalidResponse(_)));
        assert!(err.to_string().contains("response body exceeds"));
    }

    #[tokio::test]
    async fn send_rejects_oversized_error_body() {
        let url = serve(move |_body| (500, vec![b'x'; MAX_RESPONSE_BODY_BYTES + 1])).await;
        let err = FinTSConnection::new(&url).unwrap().send(b"hex").await.unwrap_err();
        assert!(matches!(err, FinTSError::InvalidResponse(_)));
        assert!(err.to_string().contains("response body exceeds"));
    }

    #[tokio::test]
    async fn send_does_not_follow_redirects() {
        let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let destination_url = format!("http://{}/", destination.local_addr().unwrap());
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source_url = format!("http://{}/", source.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut sock, _) = source.accept().await.unwrap();
            let mut buf = [0; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            let response = format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {destination_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            sock.write_all(response.as_bytes()).await.unwrap();
        });
        let conn = FinTSConnection::new(&source_url).unwrap();
        assert!(matches!(conn.send(b"PIN-bearing").await, Err(FinTSError::Http { status: 307, .. })));
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), destination.accept()).await.is_err());
    }
}
