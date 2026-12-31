//! A store backed by any S3-compatible bucket.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use object_store::aws::{AmazonS3, AmazonS3Builder};
use object_store::path::Path as ObjectPath;
use object_store::signer::Signer;
use object_store::{
    ClientOptions, GetOptions, ObjectStore, ObjectStoreExt, PutPayload, WriteMultipart,
};
use time::OffsetDateTime;
use tokio::io::AsyncReadExt;
use tokio_util::io::StreamReader;

use super::{Backend, ObjectInfo, SizedReader};
use crate::config::StorageConfig;
use crate::error::{Error, Result};

/// Files up to this size are sent in one request; larger ones as a
/// multipart upload in parts of this size (S3's minimum part is 5 MiB).
const PART_SIZE: usize = 16 * 1024 * 1024;
/// Parts of one upload in flight at once.
const UPLOAD_CONCURRENCY: usize = 4;

/// How long the bucket may go quiet. Downloads have no overall limit: a big
/// file read slowly is fine as long as data keeps arriving.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long one upload request may take. Long enough for four parts to share
/// a 1 Mbit/s uplink (about nine minutes), with room to spare.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy)]
struct Timeouts {
    idle: Duration,
    upload: Duration,
}

#[derive(Clone)]
pub struct S3Store {
    client: Arc<AmazonS3>,
    /// Same bucket with a time limit suited to sending whole parts.
    uploader: Arc<AmazonS3>,
    redirect_downloads: bool,
    bucket: String,
    endpoint: Option<String>,
    /// Optional folder inside the bucket ("ferric" → "ferric/saves/…").
    prefix: Option<String>,
}

impl S3Store {
    pub fn new(config: &StorageConfig) -> Result<Self> {
        Self::with_timeouts(
            config,
            Timeouts {
                idle: IDLE_TIMEOUT,
                upload: UPLOAD_TIMEOUT,
            },
        )
    }

    fn with_timeouts(config: &StorageConfig, timeouts: Timeouts) -> Result<Self> {
        let bucket = config
            .bucket
            .clone()
            .ok_or_else(|| Error::Internal(format!("storage {:?} needs a bucket", config.id)))?;
        let options = || {
            ClientOptions::new()
                .with_connect_timeout(Duration::from_secs(10))
                .with_allow_http(config.allow_http)
        };
        let client = build(
            config,
            &bucket,
            options()
                .with_timeout_disabled()
                .with_read_timeout(timeouts.idle),
        )?;
        // The read timeout would also count the time spent sending a request,
        // so uploads only get the overall limit.
        let uploader = build(config, &bucket, options().with_timeout(timeouts.upload))?;
        Ok(Self {
            client: Arc::new(client),
            uploader: Arc::new(uploader),
            redirect_downloads: config.redirect_downloads,
            bucket,
            endpoint: config.endpoint.clone(),
            prefix: config
                .prefix
                .as_deref()
                .map(|prefix| prefix.trim_matches('/').to_string())
                .filter(|prefix| !prefix.is_empty()),
        })
    }

    fn path(&self, key: &str) -> ObjectPath {
        match &self.prefix {
            Some(prefix) => ObjectPath::from(format!("{prefix}/{key}")),
            None => ObjectPath::from(key),
        }
    }

    fn key(&self, path: &ObjectPath) -> Option<String> {
        let full = path.as_ref();
        match &self.prefix {
            Some(prefix) => full
                .strip_prefix(prefix.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
                .map(str::to_string),
            None => Some(full.to_string()),
        }
    }
    async fn put_bytes_at(&self, path: &ObjectPath, bytes: Bytes) -> io::Result<()> {
        self.uploader
            .put(path, PutPayload::from_bytes(bytes))
            .await
            .map(|_| ())
            .map_err(to_io)
    }
}

fn build(config: &StorageConfig, bucket: &str, options: ClientOptions) -> Result<AmazonS3> {
    // AWS_* environment variables fill in anything the config leaves out.
    let mut builder = AmazonS3Builder::from_env()
        .with_bucket_name(bucket)
        .with_region(config.region.as_deref().unwrap_or("us-east-1"))
        .with_virtual_hosted_style_request(config.virtual_hosted_style)
        .with_allow_http(config.allow_http)
        .with_client_options(options);
    if let Some(endpoint) = &config.endpoint {
        builder = builder.with_endpoint(endpoint);
    }
    if let Some(key) = &config.access_key_id {
        builder = builder.with_access_key_id(key);
    }
    if let Some(secret) = &config.secret_access_key {
        builder = builder.with_secret_access_key(secret);
    }
    builder
        .build()
        .map_err(|error| Error::Internal(format!("storage {:?}: {error}", config.id)))
}

#[async_trait]
impl Backend for S3Store {
    fn describe(&self) -> String {
        let place = match &self.prefix {
            Some(prefix) => format!("s3://{}/{prefix}", self.bucket),
            None => format!("s3://{}", self.bucket),
        };
        match &self.endpoint {
            Some(endpoint) => format!("{place} at {endpoint}"),
            None => place,
        }
    }

    async fn put_file(&self, key: &str, source: &Path) -> io::Result<()> {
        let mut file = tokio::fs::File::open(source).await?;
        let size = file.metadata().await?.len();
        let path = self.path(key);
        if size <= PART_SIZE as u64 {
            let mut bytes = Vec::with_capacity(size as usize);
            file.read_to_end(&mut bytes).await?;
            return self.put_bytes_at(&path, Bytes::from(bytes)).await;
        }

        let upload = self.uploader.put_multipart(&path).await.map_err(to_io)?;
        let mut writer = WriteMultipart::new_with_chunk_size(upload, PART_SIZE);
        let mut buffer = vec![0u8; 1024 * 1024];
        let result: io::Result<()> = async {
            loop {
                let read = file.read(&mut buffer).await?;
                if read == 0 {
                    break;
                }
                writer
                    .wait_for_capacity(UPLOAD_CONCURRENCY)
                    .await
                    .map_err(to_io)?;
                writer.write(&buffer[..read]);
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => writer.finish().await.map(|_| ()).map_err(to_io),
            Err(error) => {
                let _ = writer.abort().await;
                Err(error)
            }
        }
    }

    async fn download_url(&self, key: &str, valid_for: Duration) -> io::Result<Option<String>> {
        if !self.redirect_downloads {
            return Ok(None);
        }
        let url = self
            .client
            .signed_url(reqwest::Method::GET, &self.path(key), valid_for)
            .await
            .map_err(to_io)?;
        Ok(Some(url.to_string()))
    }

    async fn put_bytes(&self, key: &str, bytes: Bytes) -> io::Result<()> {
        self.put_bytes_at(&self.path(key), bytes).await
    }

    async fn get(&self, key: &str) -> io::Result<Option<SizedReader>> {
        match self.client.get(&self.path(key)).await {
            Ok(result) => {
                let length = result.meta.size;
                let stream = result.into_stream().map_err(to_io);
                Ok(Some(SizedReader::new(StreamReader::new(stream), length)))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(to_io(error)),
        }
    }

    async fn get_range(&self, key: &str, start: u64, end: u64) -> io::Result<Option<SizedReader>> {
        let options = GetOptions::default().with_range(Some(start..end));
        match self.client.get_opts(&self.path(key), options).await {
            Ok(result) => {
                let length = result.range.end.saturating_sub(result.range.start);
                if result.range.start != start || length != end - start {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!(
                            "asked for bytes {start}..{end}, got {}..{}",
                            result.range.start, result.range.end
                        ),
                    ));
                }
                let stream = result.into_stream().map_err(to_io);
                Ok(Some(SizedReader::new(StreamReader::new(stream), length)))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(to_io(error)),
        }
    }

    async fn exists(&self, key: &str) -> io::Result<bool> {
        match self.client.head(&self.path(key)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(error) => Err(to_io(error)),
        }
    }

    async fn delete(&self, key: &str) -> io::Result<()> {
        match self.client.delete(&self.path(key)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(to_io(error)),
        }
    }

    async fn list(&self, prefix: &str) -> io::Result<Vec<ObjectInfo>> {
        // List the "folder" the prefix names, then filter exactly.
        let folder = prefix.trim_end_matches('/');
        let list_path = (!folder.is_empty()).then(|| self.path(folder));
        let mut stream = self.client.list(list_path.as_ref());
        let mut objects = Vec::new();
        while let Some(meta) = stream.next().await {
            let meta = meta.map_err(to_io)?;
            let Some(key) = self.key(&meta.location) else {
                continue;
            };
            if !key.starts_with(prefix) {
                continue;
            }
            objects.push(ObjectInfo {
                key,
                size: meta.size,
                modified: OffsetDateTime::from_unix_timestamp(meta.last_modified.timestamp())
                    .unwrap_or(OffsetDateTime::UNIX_EPOCH),
            });
        }
        Ok(objects)
    }
}

fn to_io(error: object_store::Error) -> io::Error {
    match error {
        object_store::Error::NotFound { .. } => io::Error::new(io::ErrorKind::NotFound, error),
        other => io::Error::other(other),
    }
}

#[cfg(test)]
mod tests;
