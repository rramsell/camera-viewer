//! A TCP connection to the DVR. This is the only code that writes to one, and it
//! accepts only a `Request`.

use std::time::Duration;

use bytes::BytesMut;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::wire::{Message, MessageDecoder, Request};
use super::DvrError;

const CHUNK: usize = 64 * 1024;

pub struct Link {
    stream: TcpStream,
    sequence: u32,
    /// Longest a connection, write or awaited reply may take.
    limit: Duration,
}

impl Link {
    pub async fn connect(host: &str, port: u16, limit: Duration) -> Result<Self, DvrError> {
        let stream = timeout(limit, TcpStream::connect((host, port)))
            .await
            .map_err(|_| DvrError::Unreachable)?
            .map_err(|_| DvrError::Unreachable)?;
        let _ = stream.set_nodelay(true);
        Ok(Link {
            stream,
            sequence: 0,
            limit,
        })
    }

    /// Sends a request and returns its sequence number.
    pub async fn send(&mut self, request: &Request<'_>) -> Result<u32, DvrError> {
        self.sequence = self.sequence.wrapping_add(1);
        let message = request.encode(self.sequence);
        timeout(self.limit, self.stream.write_all(message.bytes()))
            .await
            .map_err(|_| DvrError::Lost)?
            .map_err(|_| DvrError::Lost)?;
        Ok(self.sequence)
    }

    /// Adds whatever has arrived to `buf`. Loses nothing if cancelled.
    pub async fn receive(&mut self, buf: &mut BytesMut) -> Result<(), DvrError> {
        buf.reserve(CHUNK);
        match self.stream.read_buf(buf).await {
            Ok(n) if n > 0 => Ok(()),
            _ => Err(DvrError::Lost),
        }
    }

    /// Waits for the reply to a request just sent, ignoring other messages.
    pub async fn reply(
        &mut self,
        decoder: &mut MessageDecoder,
        kind: u16,
        sequence: u32,
    ) -> Result<Message, DvrError> {
        let limit = self.limit;
        let wait = async {
            loop {
                while let Some(m) = decoder.next_message().map_err(DvrError::Garbled)? {
                    if m.kind == kind && m.sequence == sequence {
                        return Ok(m);
                    }
                }
                self.receive(decoder.buffer()).await?;
            }
        };
        timeout(limit, wait).await.unwrap_or(Err(DvrError::Lost))
    }
}
