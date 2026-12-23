//! The one login shared by everything that reads recordings. It is made when first
//! needed and closed when nothing has used it for a while.

use std::sync::Arc;

use time::Date;
use tokio::sync::{mpsc, oneshot, Mutex, OwnedSemaphorePermit, Semaphore};
use tokio::time::{interval_at, sleep_until, Instant, MissedTickBehavior};

use crate::health::Part;

use super::link::Link;
use super::wire::{self, Channel, Login, MessageDecoder, Recording, Request, SessionId};
use super::{DvrError, Timing};

/// Playbacks at once. One of them is kept for saving, so viewers get the rest.
const MAX_PLAYBACKS: usize = 3;
const KEPT_FOR_SAVES: usize = 1;
/// Searches waiting for their turn.
const QUEUE: usize = 32;
/// The longest wait between logins that keep getting no answer, in login spacings.
const MAX_BACKOFF: u32 = 64;

pub struct Dvr {
    host: String,
    port: u16,
    login: Option<Login>,
    pub timing: Timing,
    state: Mutex<State>,
    viewers: Arc<Semaphore>,
    saves: Arc<Semaphore>,
    contact: Arc<std::sync::Mutex<Contact>>,
}

/// How the DVR last answered, for the Admin view.
#[derive(Clone, Copy, Default)]
struct Contact {
    ok: Option<Instant>,
    /// The last failure, unless something has worked since.
    error: Option<DvrError>,
}

impl Contact {
    fn note(contact: &std::sync::Mutex<Self>, result: Result<(), DvrError>) {
        let mut contact = contact.lock().unwrap();
        contact.error = result.err();
        if result.is_ok() {
            contact.ok = Some(Instant::now());
        }
    }
}

struct State {
    session: Option<Session>,
    /// No login is attempted before this time.
    next_login: Instant,
    /// Why the last attempt failed. Returned until `next_login`.
    failure: Option<DvrError>,
    /// Logins in a row that were sent but never answered.
    unanswered: u32,
}

/// A place among the playbacks allowed at once. Dropping it frees the place.
pub struct Slot {
    _permit: OwnedSemaphorePermit,
}

/// A handle to the signed-in main connection, which stays open while a clone of
/// `_in_use` exists.
#[derive(Clone)]
pub(super) struct Session {
    pub id: SessionId,
    searches: mpsc::Sender<Search>,
    _in_use: Arc<()>,
}

struct Search {
    channel: Channel,
    day: Date,
    reply: oneshot::Sender<Result<Vec<Recording>, DvrError>>,
}

impl Dvr {
    pub fn new(host: &str, port: u16, user: &str, password: &str, timing: Timing) -> Arc<Self> {
        Arc::new(Dvr {
            host: host.to_string(),
            port,
            login: Login::new(user, password),
            timing,
            state: Mutex::new(State {
                session: None,
                next_login: Instant::now(),
                failure: None,
                unanswered: 0,
            }),
            viewers: Arc::new(Semaphore::new(MAX_PLAYBACKS - KEPT_FOR_SAVES)),
            saves: Arc::new(Semaphore::new(KEPT_FOR_SAVES)),
            contact: Arc::default(),
        })
    }

    /// Waits briefly for a place to play a recording, since a viewer who seeks opens
    /// a new playback just as the old one closes.
    pub async fn viewer_slot(&self) -> Result<Slot, DvrError> {
        self.slot(&self.viewers).await
    }

    /// The place kept for saving, which viewers can never take.
    pub async fn save_slot(&self) -> Result<Slot, DvrError> {
        self.slot(&self.saves).await
    }

    /// Playbacks under way, and how many there may be.
    pub fn playing(&self) -> (usize, usize) {
        let free = self.viewers.available_permits() + self.saves.available_permits();
        (MAX_PLAYBACKS - free, MAX_PLAYBACKS)
    }

    /// How things stand, without asking the DVR for anything.
    pub fn health(&self) -> Part {
        let contact = *self.contact.lock().unwrap();
        let ago = |t: Instant| t.elapsed().as_secs();
        let mut part = Part {
            state: match contact {
                Contact { error: Some(_), .. } => "trouble",
                Contact { ok: Some(_), .. } => "ok",
                _ => "unknown",
            },
            ok_ago: contact.ok.map(ago),
            error: contact.error.map(DvrError::code),
            detail: contact.error.map(|e| e.to_string()),
            retry_in: None,
        };
        // It is held for as long as a login takes, which this must not wait for.
        let Ok(state) = self.state.try_lock() else {
            part.state = "connecting";
            return part;
        };
        let open = |s: &Session| !s.searches.is_closed();
        if state.session.as_ref().is_some_and(open) {
            if contact.error.is_none() {
                part.state = "connected";
            }
        } else if state.failure.is_some() {
            let left = state.next_login.checked_duration_since(Instant::now());
            part.retry_in = left.map(|d| d.as_secs());
        }
        part
    }

    async fn slot(&self, places: &Arc<Semaphore>) -> Result<Slot, DvrError> {
        let permit = places.clone().acquire_owned();
        match tokio::time::timeout(self.timing.slot, permit).await {
            Ok(Ok(permit)) => Ok(Slot { _permit: permit }),
            _ => Err(DvrError::Busy),
        }
    }

    /// Lists one camera's recordings on one day, in order.
    pub async fn search(
        self: &Arc<Self>,
        channel: Channel,
        day: Date,
    ) -> Result<Vec<Recording>, DvrError> {
        let mut result = Err(DvrError::Lost);
        // The connection may have closed for being idle just as it was needed.
        for _ in 0..2 {
            let session = self.session().await?;
            let (reply, answer) = oneshot::channel();
            let search = Search {
                channel,
                day,
                reply,
            };
            if session.searches.send(search).await.is_err() {
                continue;
            }
            result = answer.await.unwrap_or(Err(DvrError::Lost));
            if result != Err(DvrError::Lost) || !session.searches.is_closed() {
                break;
            }
        }
        result
    }

    pub(super) async fn connect(&self) -> Result<Link, DvrError> {
        Link::connect(&self.host, self.port, self.timing.reply).await
    }

    /// The signed-in session, logging in first if needed.
    pub(super) async fn session(self: &Arc<Self>) -> Result<Session, DvrError> {
        let dvr = self.clone();
        // In its own task, so that a viewer who leaves during a login cannot stop a
        // refusal from being noticed and the next login from being held back.
        tokio::spawn(async move {
            let mut state = dvr.state.lock().await;
            match &state.session {
                Some(s) if !s.searches.is_closed() => Ok(s.clone()),
                _ => dvr.log_in(&mut state).await,
            }
        })
        .await
        .unwrap_or(Err(DvrError::Lost))
    }

    async fn log_in(&self, state: &mut State) -> Result<Session, DvrError> {
        let login = self.login.as_ref().ok_or(DvrError::BadCredentials)?;
        state.session = None;
        if let Some(e) = state.failure {
            if Instant::now() < state.next_login {
                return Err(e);
            }
        }
        sleep_until(state.next_login).await;
        // Logins this close together would look like an attack to the DVR.
        state.next_login = Instant::now() + self.timing.login_spacing;

        let result = self.attempt(login, &mut state.unanswered).await;
        state.failure = result.as_ref().err().copied();
        Contact::note(&self.contact, result.as_ref().map(drop).map_err(|e| *e));
        match &result {
            Ok(session) => state.session = Some(session.clone()),
            Err(e) => {
                let wait = match e {
                    DvrError::LoginRefused(66) => self.timing.too_many_users,
                    DvrError::LoginRefused(_) => self.timing.refused,
                    // A login that gets no answer may still count as a wrong password.
                    _ => self.timing.login_spacing * (1 << state.unanswered).min(MAX_BACKOFF),
                };
                state.next_login = Instant::now() + wait.max(self.timing.login_spacing);
                eprintln!("recordings: {e}; next login in {} s", wait.as_secs());
            }
        }
        result
    }

    async fn attempt(&self, login: &Login, unanswered: &mut u32) -> Result<Session, DvrError> {
        let mut link = self.connect().await?;
        *unanswered = (*unanswered + 1).min(16);
        let sequence = link.send(&Request::Login(login)).await?;
        let mut decoder = MessageDecoder::default();
        let reply = link.reply(&mut decoder, wire::LOGIN, sequence).await?;
        *unanswered = 0;
        if reply.ack != 0 {
            return Err(DvrError::LoginRefused(reply.ack));
        }
        let id = reply
            .body()
            .and_then(|b| wire::session_id(&b))
            .ok_or(DvrError::Garbled("the DVR sent an unreadable login reply"))?;

        let (searches, queue) = mpsc::channel(QUEUE);
        let in_use = Arc::new(());
        let connection = Main {
            link,
            decoder,
            timing: self.timing,
            in_use: in_use.clone(),
            waiting: None,
            contact: self.contact.clone(),
        };
        tokio::spawn(connection.run(queue));
        Ok(Session {
            id,
            searches,
            _in_use: in_use,
        })
    }
}

/// The task that owns the main connection.
struct Main {
    link: Link,
    decoder: MessageDecoder,
    timing: Timing,
    in_use: Arc<()>,
    /// The search that has been sent, with its sequence and deadline.
    waiting: Option<(u32, Instant, Search)>,
    contact: Arc<std::sync::Mutex<Contact>>,
}

impl Main {
    async fn run(mut self, mut queue: mpsc::Receiver<Search>) {
        let error = self.serve(&mut queue).await;
        queue.close();
        let why = error.unwrap_or(DvrError::Lost);
        if let Some((_, _, search)) = self.waiting.take() {
            let _ = search.reply.send(Err(why));
        }
        // Dropping the searches still queued makes `Dvr::search` try them again.
        if let Some(e) = error {
            eprintln!("recordings: main connection closed: {e}");
            Contact::note(&self.contact, Err(e));
        }
    }

    /// Runs until the connection fails, or returns `None` once it is idle.
    async fn serve(&mut self, queue: &mut mpsc::Receiver<Search>) -> Option<DvrError> {
        let Timing {
            keepalive, silence, ..
        } = self.timing;
        let mut tick = interval_at(Instant::now() + keepalive, keepalive);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut heard = Instant::now();
        let mut used = Instant::now();
        loop {
            let deadline = self.waiting.as_ref().map(|w| w.1);
            let result = tokio::select! {
                received = self.link.receive(self.decoder.buffer()) => {
                    heard = Instant::now();
                    received.and_then(|()| self.read_messages())
                }
                _ = tick.tick() => {
                    // The handle in `Dvr` and this task's own copy are not a use.
                    if Arc::strong_count(&self.in_use) > 2 || self.waiting.is_some() {
                        used = Instant::now();
                    } else if used.elapsed() >= self.timing.idle {
                        return None;
                    }
                    self.link.send(&Request::Keepalive).await.map(drop)
                }
                () = sleep_until(heard + silence) => Err(DvrError::Lost),
                () = sleep_until(deadline.unwrap_or(heard + silence)), if deadline.is_some() => {
                    if let Some((_, _, search)) = self.waiting.take() {
                        Contact::note(&self.contact, Err(DvrError::Lost));
                        let _ = search.reply.send(Err(DvrError::Lost));
                    }
                    Ok(())
                }
                search = queue.recv(), if self.waiting.is_none() => match search {
                    Some(search) => {
                        used = Instant::now();
                        self.start(search).await
                    }
                    None => return None,
                },
            };
            if let Err(e) = result {
                return Some(e);
            }
        }
    }

    async fn start(&mut self, search: Search) -> Result<(), DvrError> {
        if search.reply.is_closed() {
            return Ok(());
        }
        let request = Request::Search {
            channel: search.channel,
            day: search.day,
        };
        let sent = self.link.send(&request).await;
        let deadline = Instant::now() + self.timing.search;
        let sequence = *sent.as_ref().unwrap_or(&0);
        self.waiting = Some((sequence, deadline, search));
        sent.map(drop)
    }

    fn read_messages(&mut self) -> Result<(), DvrError> {
        while let Some(m) = self.decoder.next_message().map_err(DvrError::Garbled)? {
            let ours = |w: &mut (u32, Instant, Search)| m.kind == wire::SEARCH && m.sequence == w.0;
            let Some((_, _, search)) = self.waiting.take_if(ours) else {
                continue;
            };
            let result = wire::search_result(&m);
            Contact::note(&self.contact, result.as_ref().map(drop).map_err(|e| *e));
            let _ = search.reply.send(result);
        }
        Ok(())
    }
}
