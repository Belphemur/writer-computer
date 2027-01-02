//! A file of a room, fetched by Writer itself with one request that is bounded in bytes and in time. The
//! SDK names the address and decrypts; nothing of its own download is used.

use super::matrix_transport::{err, map_answer, map_sdk};
use crate::features::gateway::core::transport::{FetchFailed, TransportErrorKind};
use matrix_sdk::ruma::api::auth_scheme::SendAccessToken;
use matrix_sdk::ruma::api::client::{authenticated_media, media};
use matrix_sdk::ruma::api::error::StandardErrorBody;
use matrix_sdk::ruma::api::{Metadata as _, OutgoingRequestExt as _};
use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
use matrix_sdk::Client;
use matrix_sdk_base::crypto::AttachmentDecryptor;
use std::borrow::Cow;
use std::io::Read as _;
use std::time::Duration;

/// How often a file on its way is asked whether it is still wanted: a stop, a new login and a chat that
/// ended wait no longer than this for it.
const FETCH_LOOK: Duration = Duration::from_millis(50);

/// The most that is read of an answer that is no file: what it says went wrong is a few words.
const REFUSAL_MAX: u64 = 64 * 1024;

/// The request the SDK makes for the file at `source` (`media::DefaultMediaFetcher`). `within` is its
/// whole time: without it the client's own `REQUEST_TIMEOUT` would cut a large file.
pub(super) async fn file_request(
    client: &Client,
    source: &MediaSource,
    within: Duration,
) -> Result<reqwest::Request, FetchFailed> {
    let bad = || FetchFailed::Failed(err(TransportErrorKind::Rejected, "no address of a file"));
    let uri = match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    };
    let versions = client.supported_versions().await;
    let versions = versions.map_err(|e| sdk_failed(e.into()))?;
    let (server, token) = (client.homeserver(), client.access_token());
    let token = SendAccessToken::IfRequired(token.as_deref().unwrap_or_default());
    let by = || Cow::Borrowed(&versions);
    type Authenticated = authenticated_media::get_content::v1::Request;
    let request = if Authenticated::PATH_BUILDER.is_supported(&versions) {
        let request = Authenticated::from_uri(uri).map_err(|_| bad())?;
        request.try_into_http_request::<Vec<u8>>(server.as_str(), token, by())
    } else {
        #[allow(deprecated)]
        let request = media::get_content::v3::Request::from_url(uri).map_err(|_| bad())?;
        request.try_into_http_request::<Vec<u8>>(server.as_str(), token, by())
    };
    let request = reqwest::Request::try_from(request.map_err(|_| bad())?);
    let mut request = request.map_err(|_| bad())?;
    *request.timeout_mut() = Some(within);
    Ok(request)
}

fn sdk_failed(e: matrix_sdk::Error) -> FetchFailed {
    FetchFailed::Failed(map_sdk(&e))
}

/// An error of the connection has the address in its text: only its class is kept.
fn network_failed(_: reqwest::Error) -> FetchFailed {
    FetchFailed::Failed(err(TransportErrorKind::Network, "network"))
}

/// The body of `answer` as it comes over the wire, never more than `limit` bytes of it, whether it says
/// how long it is or not. What it says reserves no memory.
async fn body_within(answer: &mut reqwest::Response, limit: u64) -> Result<Vec<u8>, FetchFailed> {
    if answer.content_length().is_some_and(|said| said > limit) {
        return Err(FetchFailed::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(network_failed)? {
        if (bytes.len() + part.len()) as u64 > limit {
            return Err(FetchFailed::TooLarge);
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

/// What the homeserver says instead of a file, classified as every other answer of it.
async fn refusal(mut answer: reqwest::Response) -> FetchFailed {
    let body = body_within(&mut answer, REFUSAL_MAX).await;
    let said: Option<StandardErrorBody> = body.ok().and_then(|b| serde_json::from_slice(&b).ok());
    let kind = said.as_ref().map(|said| &said.kind);
    FetchFailed::Failed(map_answer(answer.status().as_u16(), kind))
}

/// Decrypt what `file` names and check it against the hash its sender gave, as the SDK does.
fn unsealed(sealed: &[u8], file: EncryptedFile) -> Result<Vec<u8>, FetchFailed> {
    let mut reader = sealed;
    let mut reader =
        AttachmentDecryptor::new(&mut reader, file.into()).map_err(|e| sdk_failed(e.into()))?;
    let mut bytes = Vec::with_capacity(sealed.len());
    // the hash is checked at the end: nothing of a file that fails is given on
    reader
        .read_to_end(&mut bytes)
        .map_err(|e| sdk_failed(e.into()))?;
    Ok(bytes)
}

/// Download the file at `source` with one request of `http`, and decrypt an encrypted one. A plain address
/// names no key and no hash: its bytes are what the homeserver says they are. The SDK's own download has
/// no limit that could be set, and with its progress observed it reserves what the `Content-Length` says,
/// so a wrong one ends the process: Writer reads the bytes itself and the SDK only decrypts them. They
/// are in memory alone. `stop` is looked at while they come, and leaving drops the connection.
pub(super) async fn download(
    http: &reqwest::Client,
    client: &Client,
    source: MediaSource,
    limit: u64,
    within: Duration,
    stop: impl Fn() -> bool,
) -> Result<Vec<u8>, FetchFailed> {
    let bytes = async {
        let request = file_request(client, &source, within).await?;
        let answer = http.execute(request).await;
        let mut answer = answer.map_err(network_failed)?;
        if !answer.status().is_success() {
            return Err(refusal(answer).await);
        }
        let bytes = body_within(&mut answer, limit).await?;
        match source {
            MediaSource::Plain(_) => Ok(bytes),
            MediaSource::Encrypted(file) => unsealed(&bytes, *file),
        }
    };
    tokio::pin!(bytes);
    loop {
        tokio::select! {
            done = &mut bytes => return done,
            () = tokio::time::sleep(FETCH_LOOK) => {}
        }
        if stop() {
            let stopped = err(TransportErrorKind::Network, "the download was stopped");
            return Err(FetchFailed::Failed(stopped));
        }
    }
}
