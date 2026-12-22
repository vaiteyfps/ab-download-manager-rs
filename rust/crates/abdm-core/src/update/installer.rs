//! Getting the installer, and making sure that it is the one the publisher signed.

use super::{Source, UpdateInfo, failed};
use crate::{Result, checksum, files};
use reqwest::{Client, Response};
use std::io;
use std::path::{Path, PathBuf};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;

/// Download the installer into `folder` and check it. The folder has to be a new one that only
/// this update uses. `progress` is told the bytes so far, and all of them.
pub async fn download(client: &Client, source: &Source, info: &UpdateInfo, folder: &Path, progress: impl Fn(u64, u64)) -> Result<PathBuf> {
    let response = source.asset(client, info.asset_id).await?;
    let path = folder.join(&info.file);
    // Fails if there is a file already, which somebody else must have put there.
    let file = File::create_new(&path).await?;
    let result = async {
        save(response, file, info.size, progress).await?;
        check_download(&path, info).await
    }
    .await;
    if result.is_err() {
        files::remove_if_exists(&path);
    }
    result.map(|()| path)
}

/// Check the installer again, right before it is run. Reads the whole file on this thread.
pub fn verify_file(path: &Path, info: &UpdateInfo) -> Result<()> {
    if is_signed_installer(path, info)? { Ok(()) } else { Err(failed("the installer changed on disk; refusing to run it")) }
}

/// Write to `file` what the server sends, but never more than `size` bytes.
async fn save(mut response: Response, mut file: File, size: u64, progress: impl Fn(u64, u64)) -> Result<()> {
    let mut received = 0;
    while let Some(chunk) = response.chunk().await? {
        received += chunk.len() as u64;
        if received > size {
            return Err(failed("the downloaded installer is larger than announced"));
        }
        file.write_all(&chunk).await?;
        progress(received, size);
    }
    // Only this reports whether the last write worked.
    file.flush().await?;
    Ok(file.sync_all().await?)
}

async fn check_download(path: &Path, info: &UpdateInfo) -> Result<()> {
    let (path, info) = (path.to_path_buf(), info.clone());
    let is_signed = files::blocking(move || is_signed_installer(&path, &info)).await?;
    if is_signed { Ok(()) } else { Err(failed("the downloaded installer does not match the signed hash")) }
}

fn is_signed_installer(path: &Path, info: &UpdateInfo) -> io::Result<bool> {
    Ok(path.metadata()?.len() == info.size && checksum::sha256(path)? == info.sha256)
}
