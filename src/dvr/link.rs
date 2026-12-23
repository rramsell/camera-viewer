//! A TCP connection to the DVR. This is the only code that writes to one, and it
//! accepts only a `Request`.

use std::future::Future;
use std::time::Duration;

use bytes::BytesMut;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::wire::{Message, MessageDecoder, Request};
use super::DvrError;

const CHUNK: usize = 64 * 1024;
/// The DVR sometimes loses a request to connect, and the system only repeats it after
/// a second. It normally answers within 20 ms.
const SECOND_TRY: Duration = Duration::from_millis(250);

/// Tries again beside the first attempt if that takes longer than `wait`, and uses
/// whichever finishes first.
async fn race<T, F: Future<Output = T>>(attempt: impl Fn() -> F, wait: Duration) -> T {
    let first = attempt();
    tokio::pin!(first);
    if let Ok(done) = timeout(wait, &mut first).await {
        return done;
    }
    tokio::select! {
        done = &mut first => done,
        done = attempt() => done,
    }
}

pub struct Link {
    stream: TcpStream,
    sequence: u32,
    /// Longest a connection, write or awaited reply may take.
    limit: Duration,
}

impl Link {
    pub async fn connect(host: &str, port: u16, limit: Duration) -> Result<Self, DvrError> {
        let connect = || TcpStream::connect((host, port));
        let stream = timeout(limit, race(connect, SECOND_TRY))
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_lost_attempt_is_overtaken_by_a_second() {
        let started = tokio::time::Instant::now();
        let tries = Cell::new(0);
        let attempt = || {
            tries.set(tries.get() + 1);
            let n = tries.get();
            async move {
                if n == 1 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                n
            }
        };
        assert_eq!(race(attempt, SECOND_TRY).await, 2);
        assert_eq!(started.elapsed(), SECOND_TRY);
        assert_eq!(race(attempt, SECOND_TRY).await, 3, "at once");
        assert_eq!(tries.get(), 3, "a quick answer needs no second try");
    }
}
