//! Only control messages are JSON. File bytes stay in a bounded binary stream.
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::net::SocketAddrV6;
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
    Ping {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        refresh_ipv6: bool,
    },
    Send {
        summary: crate::transfer::Summary,
    },
    // A separate variant keeps automatic reconnects fail-closed even if
    // the receiving process was replaced by an older binary.
    Resume {
        summary: crate::transfer::Summary,
        attempt: u8,
        epoch: u64,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Ok {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ipv6: Vec<SocketAddrV6>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_epoch: Option<u64>,
    },
    Paired {
        name: String,
        addr: EndpointAddr,
    },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_refresh_works_with_v1_unit_messages_in_both_directions() {
        // v0.1.0 used internally tagged unit variants with no extra fields.
        #[derive(Deserialize)]
        #[serde(tag = "op", rename_all = "snake_case")]
        enum OldHello {
            Ping,
        }
        #[derive(Deserialize)]
        #[serde(tag = "result", rename_all = "snake_case")]
        enum OldReply {
            Ok,
        }
        let ping = serde_json::to_value(Hello::Ping { refresh_ipv6: true }).unwrap();
        let reply = serde_json::to_value(Reply::Ok {
            ipv6: vec!["[2001:db8::1]:99".parse().unwrap()],
            resume_epoch: Some(3),
        })
        .unwrap();
        assert!(serde_json::from_value::<OldHello>(ping).is_ok());
        assert!(serde_json::from_value::<OldReply>(reply).is_ok());
        assert!(matches!(
            serde_json::from_str(r#"{"op":"ping"}"#),
            Ok(Hello::Ping {
                refresh_ipv6: false
            })
        ));
        assert!(
            matches!(serde_json::from_str(r#"{"result":"ok"}"#), Ok(Reply::Ok { ipv6, resume_epoch: None }) if ipv6.is_empty())
        );
    }
}
