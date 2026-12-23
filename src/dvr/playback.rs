//! One recording being read from the DVR, on a connection of its own.

use std::sync::Arc;
use std::time::Duration;

use time::PrimitiveDateTime;
use tokio::time::{timeout, Instant};

use super::link::Link;
use super::session::{Dvr, Session, Slot};
use super::wire::{
    Assembler, Channel, Frame, MessageDecoder, Packet, PacketDecoder, Request, OPEN_PLAYBACK,
};
use super::DvrError;

/// Unanswered requests for data in a row before giving up.
const MAX_ASKS: u32 = 4;
/// Packets handled in a row before others get a turn. The largest frames have 272.
const TURN: u32 = 512;

/// Dropping this closes its connection.
pub struct Playback {
    link: Link,
    packets: PacketDecoder,
    frames: Assembler,
    ended: bool,
    /// How long it took to have a signed-in session, to connect, and to be answered.
    pub took: [Duration; 3],
    ask_again: Duration,
    /// Keeps the main connection signed in, which the DVR requires during playback.
    _session: Session,
}

impl Dvr {
    /// Starts reading `channel` from `start` to `end`. Nothing more is read from the
    /// DVR than is asked for with `next_frame`.
    pub async fn play(
        self: &Arc<Self>,
        _slot: &Slot,
        channel: Channel,
        start: PrimitiveDateTime,
        end: PrimitiveDateTime,
    ) -> Result<Playback, DvrError> {
        let started = Instant::now();
        let session = self.session().await?;
        let signed_in = started.elapsed();
        let mut link = self.connect().await?;
        let connected = started.elapsed();
        let open = Request::OpenPlayback {
            session: session.id,
            channel,
            start,
            end,
        };
        let sequence = link.send(&open).await?;
        let mut decoder = MessageDecoder::default();
        let reply = link.reply(&mut decoder, OPEN_PLAYBACK, sequence).await?;
        if reply.ack != 0 {
            return Err(DvrError::Refused(reply.ack));
        }
        link.send(&Request::MoreData).await?;
        Ok(Playback {
            link,
            packets: PacketDecoder::new(decoder.into_rest()),
            frames: Assembler::default(),
            ended: false,
            took: [
                signed_in,
                connected.saturating_sub(signed_in),
                started.elapsed().saturating_sub(connected),
            ],
            ask_again: self.timing.ask_again,
            _session: session,
        })
    }
}

impl Playback {
    /// The next frame, or `None` at the end of the recording. While this is not
    /// being called, unread data fills the connection and the DVR has to wait.
    pub async fn next_frame(&mut self) -> Result<Option<Frame>, DvrError> {
        let (mut asks, mut handled) = (0, 0u32);
        while !self.ended {
            while let Some(packet) = self.packets.next_packet() {
                handled += 1;
                if handled.is_multiple_of(TURN) {
                    tokio::task::yield_now().await;
                }
                match packet {
                    Packet::End => {
                        self.ended = true;
                        return Ok(None);
                    }
                    Packet::Other => {}
                    Packet::Fragment(f) => {
                        let joined = self.frames.add(&f).map_err(DvrError::Garbled)?;
                        if let Some(frame) = joined.as_ref().and_then(Frame::parse) {
                            return Ok(Some(frame));
                        }
                    }
                }
            }
            match timeout(self.ask_again, self.link.receive(self.packets.buffer())).await {
                Ok(received) => {
                    received?;
                    asks = 0;
                }
                Err(_) if asks < MAX_ASKS => {
                    asks += 1;
                    self.link.send(&Request::MoreData).await?;
                }
                Err(_) => return Err(DvrError::Lost),
            }
        }
        Ok(None)
    }
}
