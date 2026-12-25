use std::{io, str};

use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::{ApiVersion, Error, secret::SecretScrubber};

const MAX_RESPONSE_BYTES: u64 = 64 * 1024;

pub(crate) async fn fetch<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    authority: &str,
    api_key: &SecretScrubber,
) -> crate::Result<Option<Vec<String>>> {
    let request =
        format!("GET /api/versions HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).await.is_err() || stream.flush().await.is_err() {
        return Ok(None);
    }
    // One extra byte distinguishes an oversized close-delimited reply from EOF at the cap.
    let mut reader = BufReader::new(stream.take(MAX_RESPONSE_BYTES + 1));
    let result = read_versions(&mut reader, api_key).await;
    if reader.get_ref().limit() == 0 && reader.buffer().is_empty() {
        return Ok(None);
    }
    result
}

async fn read_versions(
    reader: &mut (impl AsyncBufRead + Unpin),
    api_key: &SecretScrubber,
) -> crate::Result<Option<Vec<String>>> {
    let mut head = Vec::new();
    if read_head(reader, &mut head).await.is_err() {
        return Ok(None);
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    if !matches!(response.parse(&head), Ok(httparse::Status::Complete(_))) {
        return Ok(None);
    }
    let header = |name: &str| {
        response
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value)
    };
    match response.code {
        Some(status @ 300..=399) => Err(Error::Redirected {
            status,
            target: header("location")
                .and_then(|bytes| HeaderValue::from_bytes(bytes).ok())
                .and_then(|value| value.to_str().ok().map(|text| api_key.scrub_text(text))),
        }),
        Some(200) => {
            let body = read_body(
                reader,
                header("transfer-encoding"),
                header("content-length"),
            )
            .await;
            Ok(body.ok().as_deref().and_then(decode_versions))
        }
        _ => Ok(None),
    }
}

async fn read_head(reader: &mut (impl AsyncBufRead + Unpin), head: &mut Vec<u8>) -> io::Result<()> {
    loop {
        let offset = head.len();
        if reader.read_until(b'\n', head).await? == 0 {
            return Err(invalid_response());
        }
        if head.get(offset..) == Some(b"\r\n") {
            return Ok(());
        }
    }
}

async fn read_body(
    reader: &mut (impl AsyncBufRead + Unpin),
    transfer_encoding: Option<&[u8]>,
    content_length: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    match (transfer_encoding, content_length) {
        (Some(encoding), None) if encoding.eq_ignore_ascii_case(b"chunked") => {
            read_chunks(reader, &mut body).await?;
        }
        (None, Some(length)) => {
            let length = str::from_utf8(length)
                .ok()
                .and_then(|text| text.parse().ok())
                .ok_or_else(invalid_response)?;
            read_bytes(reader, &mut body, length).await?;
        }
        (None, None) => {
            reader.read_to_end(&mut body).await?;
        }
        _ => return Err(invalid_response()),
    }
    Ok(body)
}

async fn read_chunks(
    reader: &mut (impl AsyncBufRead + Unpin),
    body: &mut Vec<u8>,
) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line).await?;
        let Ok(httparse::Status::Complete((_, length))) = httparse::parse_chunk_size(&line) else {
            return Err(invalid_response());
        };
        if length == 0 {
            return read_head(reader, &mut line).await;
        }
        read_bytes(reader, body, length).await?;
        let mut delimiter = [0; 2];
        reader.read_exact(&mut delimiter).await?;
        if delimiter != *b"\r\n" {
            return Err(invalid_response());
        }
    }
}

async fn read_bytes(
    reader: &mut (impl AsyncRead + Unpin),
    body: &mut Vec<u8>,
    length: u64,
) -> io::Result<()> {
    if length > MAX_RESPONSE_BYTES || reader.take(length).read_to_end(body).await? as u64 != length
    {
        return Err(invalid_response());
    }
    Ok(())
}

fn invalid_response() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn decode_versions(body: &[u8]) -> Option<Vec<String>> {
    let versions: Vec<String> = serde_json::from_slice(body).ok()?;
    versions
        .iter()
        .all(|value| version_parts(value).is_some())
        .then_some(versions)
}

pub(crate) fn version_parts(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.strip_prefix('v')?.split('.');
    let mut number = || {
        let part = parts.next()?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then_some(part)?
            .parse()
            .ok()
    };
    let parts_tuple = (number()?, number()?, number()?);
    parts.next().is_none().then_some(parts_tuple)
}

pub(crate) fn message(requested: &str, served: Option<&[String]>) -> String {
    let newest = served
        .unwrap_or_default()
        .iter()
        .filter_map(|v| version_parts(v).map(|parts| (parts, v)))
        .max();
    let Some((parts, version)) = newest else {
        return format!(
            "truenas-rs asks for {requested}. The address may not be a TrueNAS API at all."
        );
    };
    let guidance = if requested == ApiVersion::PINNED && Some(parts) < version_parts(requested) {
        format!(
            ", which needs TrueNAS {} or later",
            ApiVersion::PINNED_SINCE
        )
    } else {
        String::new()
    };
    format!(
        "This TrueNAS serves API versions up to {version}. truenas-rs asks for {requested}{guidance}."
    )
}
