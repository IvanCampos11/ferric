//! Timeouts, against a stand-in bucket that answers slowly on purpose.

use std::time::Duration;

use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{S3Store, Timeouts};
use crate::config::{StorageConfig, StorageKind};
use crate::storage::Backend;

const IDLE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
enum Bucket {
    /// Sends a download in pieces with this pause before each.
    Dribble(Duration),
    /// Takes this long to answer an upload.
    SlowToAccept(Duration),
}

async fn serve(mut socket: TcpStream, bucket: Bucket) -> std::io::Result<()> {
    // The whole request: headers, then as much body as they announce.
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = socket.read(&mut buffer).await?;
        if read == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
        if let Some(end) = text.find("\r\n\r\n") {
            let body: usize = text
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            if request.len() >= end + 4 + body {
                break;
            }
        }
    }
    match bucket {
        Bucket::Dribble(pause) => {
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\
                      Last-Modified: Thu, 01 Jan 2026 00:00:00 GMT\r\n\
                      Connection: close\r\n\r\n",
                )
                .await?;
            for byte in b"0123456789" {
                tokio::time::sleep(pause).await;
                socket.write_all(&[*byte]).await?;
            }
        }
        Bucket::SlowToAccept(wait) => {
            tokio::time::sleep(wait).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nETag: \"1\"\r\nContent-Length: 0\r\n\
                      Connection: close\r\n\r\n",
                )
                .await?;
        }
    }
    socket.shutdown().await
}

async fn store(bucket: Bucket) -> S3Store {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, bucket));
        }
    });
    let config = StorageConfig {
        id: "slow".into(),
        kind: StorageKind::S3,
        path: None,
        bucket: Some("test".into()),
        region: None,
        endpoint: Some(format!("http://{address}")),
        access_key_id: Some("key".into()),
        secret_access_key: Some("secret".into()),
        prefix: None,
        virtual_hosted_style: false,
        allow_http: true,
        redirect_downloads: false,
    };
    let timeouts = Timeouts {
        idle: IDLE,
        upload: Duration::from_secs(30),
    };
    S3Store::with_timeouts(&config, timeouts).unwrap()
}

async fn read_all(store: &S3Store) -> std::io::Result<Vec<u8>> {
    let mut reader = store.get("file").await?.expect("the file is there");
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await?;
    Ok(bytes)
}

#[tokio::test]
async fn a_long_download_finishes_while_data_keeps_arriving() {
    // Two seconds in all, several times the idle limit.
    let store = store(Bucket::Dribble(Duration::from_millis(200))).await;
    assert_eq!(read_all(&store).await.unwrap(), b"0123456789");
}

#[tokio::test]
async fn a_stalled_download_fails() {
    let store = store(Bucket::Dribble(Duration::from_secs(3))).await;
    assert!(read_all(&store).await.is_err());
}

#[tokio::test]
async fn a_slow_upload_is_not_cut_off_by_the_idle_limit() {
    let store = store(Bucket::SlowToAccept(Duration::from_secs(2))).await;
    store
        .put_bytes("file", Bytes::from_static(b"data"))
        .await
        .unwrap();
}
