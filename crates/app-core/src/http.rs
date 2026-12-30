// SPDX-License-Identifier: AGPL-3.0-only
//! Downloads.

use crate::Result;
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;
use ureq::Agent;

const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Reads an address, with an API key or without, of at most this many bytes.
pub type Get<'a> = &'a dyn Fn(&str, Option<&str>, usize) -> Result<Reply>;

fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(TIMEOUT))
            .user_agent("OpenDS5")
            .build()
            .into()
    })
}

pub fn get(url: &str, key: Option<&str>, limit: usize) -> Result<Reply> {
    let mut request = agent().get(url).config().timeout_global(Some(TIMEOUT)).build();
    if let Some(key) = key {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    let mut response = request.call()?;
    let status = response.status().as_u16();
    let mut body = Vec::new();
    response.body_mut().as_reader().take(limit as u64 + 1).read_to_end(&mut body)?;
    if body.len() > limit {
        return Err(format!("The answer of {url} exceeds {limit} bytes").into());
    }
    Ok(Reply { status, body })
}

/// Reads a text; anything but success is an error.
pub fn get_text(url: &str, limit: usize) -> Result<String> {
    let reply = get(url, None, limit)?;
    if !reply.is_ok() {
        return Err(format!("Request failed with status {}", reply.status).into());
    }
    Ok(String::from_utf8(reply.body)?)
}

/// Passes a large file on in pieces, with what has arrived and the whole
/// size. Only a stall ends it, however slow the connection is.
pub fn download(url: &str, mut piece: impl FnMut(&[u8], u64, u64) -> Result<()>) -> Result<()> {
    const STALL: Duration = Duration::from_secs(60);
    let request = agent().get(url).config().timeout_recv_response(Some(STALL)).build();
    let mut response = request.call()?;
    if !response.status().is_success() {
        return Err(format!("download failed ({})", response.status().as_u16()).into());
    }
    let length = response.headers().get("content-length").and_then(|length| length.to_str().ok());
    let total = length.and_then(|length| length.parse().ok()).unwrap_or(0);
    let mut body = response.body_mut().with_config().limit(u64::MAX).reader();
    let (sender, receiver) = std::sync::mpsc::sync_channel::<std::io::Result<Vec<u8>>>(4);
    std::thread::scope(|scope| {
        let reading = scope.spawn(move || {
            loop {
                let mut chunk = vec![0; 65_536];
                let read = body.read(&mut chunk);
                let ended = !matches!(read, Ok(1..));
                chunk.truncate(*read.as_ref().unwrap_or(&0));
                if sender.send(read.map(|_| chunk)).is_err() || ended {
                    break;
                }
            }
        });
        let mut received = 0;
        while let Ok(chunk) = receiver.recv_timeout(STALL) {
            let chunk = chunk?;
            if chunk.is_empty() {
                return Ok(());
            }
            received += chunk.len() as u64;
            piece(&chunk, received, total)?;
        }
        drop(reading);
        Err("download stalled".into())
    })
}
