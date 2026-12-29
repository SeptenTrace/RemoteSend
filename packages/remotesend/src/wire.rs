//! Only control messages are JSON. File bytes stay in a bounded binary stream.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const ALPN: &[u8] = b"remotesend/1";
const MAX: usize = 16 * 1024;
const PREFIX: &str = "rs1_";

#[derive(Serialize, Deserialize)]
pub struct Ticket {
    pub addr: EndpointAddr,
    pub token: [u8; 32],
}

impl Ticket {
    pub fn encode(&self) -> Result<String> {
        Ok(format!("{PREFIX}{}", B64.encode(serde_json::to_vec(self)?)))
    }
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        ensure!(
            text.len() <= MAX && text.starts_with(PREFIX),
            "invalid RemoteSend invitation"
        );
        Ok(serde_json::from_slice(&B64.decode(&text[PREFIX.len()..])?)?)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Hello {
    Pair {
        token: [u8; 32],
        name: String,
        addr: EndpointAddr,
    },
    Ping,
    Send {
        summary: crate::transfer::Summary,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Ok,
    Paired { name: String, addr: EndpointAddr },
    Denied,
    Busy,
}

pub async fn read<T: DeserializeOwned>(s: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let length = s.read_u32().await? as usize;
    ensure!((1..=MAX).contains(&length), "invalid control frame length");
    let mut body = vec![0; length];
    s.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

pub async fn write<T: Serialize>(s: &mut (impl AsyncWrite + Unpin), msg: &T) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    ensure!(body.len() <= MAX, "control frame too large");
    s.write_u32(body.len() as u32).await?;
    s.write_all(&body).await?;
    s.flush().await?;
    Ok(())
}
