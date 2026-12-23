// Plays one recording. Every seek outside the loaded part opens a new stream, and
// everything belonging to one stream is kept in `run`, so that whatever an older one
// still sends is ignored.

import { $, canPlay, checkSignedIn, dropVideo, explainInto, el, openVideo, report, setIcon, setText, signedOut, socketUrl, toggleFull } from './dom.js';
import { LatestSeek, Times, credit, isBuffered } from './playback.js';
import { createSaver } from './trim.js';
import { dateAt, format, parse, position, shortDate, shownClock } from './time.js';

/** How long a paused player keeps its connection. */
const PARK_AFTER = 30_000;
const HIDE_CONTROLS_AFTER = 3000;
const MAX_RECONNECTS = 3;

/** `onMove` gets the DVR time on the screen, `onClose` and `onStep` the buttons. */
export function createPlayer(saves, { onClose, onStep, onMove }) {
  const player = $('player'), screen = $('player-screen'), veil = $('player-veil'), scrub = $('scrub'), still = $('still');
  let rec = null, place = 0, playing = false, finished = false, speed = 1;
  let run = null, moving = false, dragging = false, reconnects = 0;
  let parkTimer, reconnectTimer, idleTimer, spinnerTimer, resume = false, problem = null;
  const seek = new LatestSeek(open);
  const saver = createSaver(saves, {
    preview: at => seekTo(Math.min(at, rec.end - 1)),
    // What is being chosen should stand still.
    onTrim: on => { if (on && playing) pause(); player.classList.toggle('trimming', on); wakeControls(); },
  });

  function show() {
    const at = finished ? rec.end : Math.min(place, rec.end);
    if (!dragging) scrub.value = Math.floor(at - rec.start);
    const total = rec.end - rec.start;
    scrub.style.setProperty('--done', `${total ? (at - rec.start) / total * 100 : 0}%`);
    scrub.setAttribute('aria-valuetext', shownClock(at));
    setText($('stamp'), `${shortDate(dateAt(at))}, ${shownClock(at)}`);
    setText($('elapsed'), position(at - rec.start));
    setIcon($('play'), playing ? 'pause' : 'play');
    $('play').setAttribute('aria-label', playing ? 'Pause' : 'Play');
    player.dataset.state = problem ? 'problem' : playing ? 'playing' : finished ? 'finished' : 'paused';
    saver.place = at;
    onMove(at);
  }

  function waiting(on) {
    clearTimeout(spinnerTimer);
    if (problem) return;
    if (!on) veil.replaceChildren();
    // A short wait passes without a flash.
    else if (!veil.firstChild) spinnerTimer = setTimeout(() => veil.replaceChildren(
      el('span', { className: 'spinner' }), el('span', { className: 'hidden-text', textContent: 'Loading' })), 250);
  }

  /** Drops the stream, leaving its last picture on the screen. */
  function drop() {
    clearTimeout(parkTimer);
    clearTimeout(reconnectTimer);
    const old = run;
    run = null;
    if (!old) return;
    old.socket?.close();
    if (old.video.readyState >= 2 && old.video.videoWidth) {
      still.width = old.video.videoWidth;
      still.height = old.video.videoHeight;
      still.getContext('2d').drawImage(old.video, 0, 0);
      still.hidden = false;
    }
    dropVideo(old.video);
  }

  function fail(code) {
    seek.cancel();
    drop();
    moving = false;
    playing = false;
    problem = code;
    clearTimeout(spinnerTimer);
    const again = () => { reconnects = 0; playing = true; seek.now(place); };
    veil.replaceChildren(explainInto(code, code === 'unsupported' ? null : again));
    show();
    wakeControls();
  }

  function open(at, wanted) {
    if (!wanted()) return;
    drop();
    moving = false;
    finished = false;
    problem = null;
    // Pictures start at the first keyframe after the time asked for.
    place = Math.max(rec.start, Math.min(at, rec.end - 2));
    if (veil.querySelector('.problem')) veil.replaceChildren();
    waiting(true);
    const my = { queue: [], times: null, granted: 0, done: false, parked: false, buffer: null, socket: null };
    Object.assign(my, openVideo(() => { if (run === my && !my.parked) connect(my); }));
    run = my;
    const { video } = my;
    const on = (name, act) => video.addEventListener(name, () => { if (run === my) act(); });
    video.defaultPlaybackRate = video.playbackRate = speed;
    on('loadeddata', () => { still.hidden = true; reconnects = 0; waiting(false); });
    on('playing', () => waiting(false));
    on('seeked', () => waiting(false));
    on('waiting', () => waiting(true));
    on('timeupdate', () => follow(my));
    on('ended', () => { playing = false; finished = true; waiting(false); show(); wakeControls(); });
    on('error', () => { report(`recording: ${video.error?.code} ${video.error?.message}`); fail('failed'); });
    // The browser or a headset may pause it as well.
    on('pause', () => { if (playing && !video.ended && !moving && !dragging) pause(); });
    screen.prepend(video);
    if (playing) video.play().catch(() => {}); else parkLater();
    show();
  }

  function connect(my) {
    const query = new URLSearchParams({ start: format(place), end: format(rec.end) });
    const socket = my.socket = new WebSocket(socketUrl(`/ws/playback/${rec.cam}?${query}`));
    socket.binaryType = 'arraybuffer';
    socket.onmessage = e => {
      if (run !== my) return;
      if (typeof e.data !== 'string') { my.queue.push(e.data); pump(my); return; }
      const note = JSON.parse(e.data);
      if (note.type === 'start') {
        if (!canPlay(note.codec)) { fail('unsupported'); return; }
        my.times = new Times(parse(note.time));
        my.buffer = my.source.addSourceBuffer(`video/mp4; codecs="${note.codec}"`);
        my.buffer.addEventListener('updateend', () => { if (run === my) pump(my); });
        grant(my);
      } else if (note.type === 'time') my.times.mark(note.media, parse(note.time));
      else if (note.type === 'end') { my.done = true; pump(my); }
      else if (note.type === 'error') { my.done = true; fail(note.code); }
    };
    socket.onclose = e => {
      if (run !== my) return;
      my.socket = null;
      if (e.code === 4001) { drop(); signedOut(); }
      else if (!my.done && !my.parked) lost();
    };
  }

  function lost() {
    checkSignedIn();
    if (!navigator.onLine) { resume = playing; fail('offline'); return; }
    if (++reconnects > MAX_RECONNECTS) { fail('connection'); return; }
    waiting(true);
    const at = place;
    reconnectTimer = setTimeout(() => seek.now(at), 1000 * reconnects);
  }

  function pump(my) {
    const { buffer, source, queue, video } = my;
    if (!buffer || buffer.updating || source.readyState !== 'open') return;
    const from = buffer.buffered.length ? buffer.buffered.start(0) : 0;
    try {
      if (queue.length) {
        buffer.appendBuffer(queue[0]);
        queue.shift();
      } else if (my.done) source.endOfStream();
      else if (video.currentTime - from > 60) buffer.remove(from, video.currentTime - 30);
    } catch (e) {
      // Full: make room behind, or wait until some has been watched.
      if (e.name !== 'QuotaExceededError') { report(`recording: ${e.name}`); fail('failed'); }
      else if (video.currentTime - from > 3) buffer.remove(from, video.currentTime - 2);
    }
  }

  function grant(my) {
    const until = credit(my.video.currentTime, my.video.paused, my.granted);
    if (until === null || my.socket?.readyState !== WebSocket.OPEN) return;
    my.granted = until;
    my.socket.send(JSON.stringify({ type: 'credit', until }));
  }

  function follow(my) {
    if (moving || dragging || !my.times || finished) return;
    place = my.times.toDvr(my.video.currentTime);
    show();
  }

  /** Gives up the connection, but keeps the picture and the place. */
  function park() {
    clearTimeout(parkTimer);
    clearTimeout(reconnectTimer);
    if (!run || run.done) return;
    run.parked = true;
    run.socket?.close();
  }
  function parkLater() {
    clearTimeout(parkTimer);
    parkTimer = setTimeout(park, PARK_AFTER);
  }

  function play() {
    clearTimeout(parkTimer);
    playing = true;
    if (finished) seekTo(rec.start);
    else if (!run || run.parked || problem) seek.now(place);
    else if (!moving) run.video.play().catch(() => {});
    show();
    wakeControls();
  }

  function pause() {
    playing = false;
    run?.video.pause();
    parkLater();
    show();
    wakeControls();
  }

  function seekTo(time) {
    place = Math.max(rec.start, Math.min(time, rec.end));
    finished = false;
    const media = run?.times?.toMedia(place), ranges = run?.buffer?.buffered;
    const loaded = ranges && Array.from({ length: ranges.length }, (_, i) => [ranges.start(i), ranges.end(i)]);
    if (loaded && !problem && isBuffered(loaded, media)) {
      seek.cancel();
      moving = false;
      run.video.currentTime = media;
      // Parked streams can't go on from here, so playing opens a new one.
      if (playing && !run.parked) run.video.play().catch(() => {});
      else if (playing) seek.now(place);
    } else {
      moving = true;
      run?.video.pause();
      waiting(true);
      seek.to(place);
    }
    show();
  }

  function wakeControls() {
    player.classList.remove('idle');
    clearTimeout(idleTimer);
    idleTimer = setTimeout(() => {
      if (playing && !dragging && !saver.trimming && !player.querySelector('.controls :focus-visible')) player.classList.add('idle');
    }, HIDE_CONTROLS_AFTER);
  }

  function setSpeed(value) {
    speed = value;
    if (run) run.video.defaultPlaybackRate = run.video.playbackRate = speed;
    setText($('speed'), `${speed}×`);
    $('speed').setAttribute('aria-label', `Speed ${speed}×`);
  }

  const toggle = () => (playing ? pause() : play());
  const full = () => toggleFull(player, run?.video);
  scrub.addEventListener('input', () => { dragging = true; seekTo(rec.start + Number(scrub.value)); });
  scrub.addEventListener('change', () => { dragging = false; show(); });
  $('play').addEventListener('click', toggle);
  $('back10').addEventListener('click', () => seekTo(place - 10));
  $('previous').addEventListener('click', () => onStep(-1));
  $('next').addEventListener('click', () => onStep(1));
  $('speed').addEventListener('click', () => setSpeed(speed === 1 ? 2 : 1));
  $('player-full').addEventListener('click', full);
  $('player-close').addEventListener('click', () => {
    if (document.fullscreenElement) document.exitFullscreen();
    else onClose();
  });
  document.addEventListener('fullscreenchange', () => {
    const on = !!document.fullscreenElement;
    setIcon($('player-full'), on ? 'unfull' : 'full');
    $('player-full').setAttribute('aria-label', on ? 'Leave full screen' : 'Full screen');
    wakeControls();
  });

  let wasIdle = false;
  player.addEventListener('pointerdown', () => { wasIdle = player.classList.contains('idle'); wakeControls(); }, true);
  player.addEventListener('pointermove', e => { if (e.pointerType === 'mouse') wakeControls(); });
  player.addEventListener('focusin', wakeControls);
  screen.addEventListener('click', e => {
    if (e.target.closest('button')) return;
    // Where the controls cover the video, the first tap brings them back.
    const covered = document.fullscreenElement || matchMedia('(orientation: landscape) and (max-height: 500px)').matches;
    if (!(covered && wasIdle) && !problem) toggle();
  });
  setInterval(() => { if (run) { grant(run); pump(run); } }, 1000);
  setSpeed(1);
  still.hidden = true;

  return {
    /** Opens a recording: {cam, name, start, end}, from `at` if given. */
    load(recording, at = recording.start) {
      drop();
      still.hidden = true;
      rec = recording;
      playing = true;
      reconnects = 0;
      scrub.max = rec.end - rec.start;
      setText($('player-name'), rec.name);
      setText($('total'), position(rec.end - rec.start));
      player.hidden = false;
      saver.load(rec);
      wakeControls();
      seek.now(at);
    },
    close() {
      seek.cancel();
      drop();
      saver.close();
      rec = problem = null;
      resume = playing = moving = dragging = false;
      veil.replaceChildren();
      player.hidden = true;
    },
    /** Which of the buttons for other recordings lead anywhere. */
    neighbours(previous, next) {
      for (const [id, there, name] of [['previous', previous, 'Previous'], ['next', next, 'Next']]) {
        $(id).disabled = !there;
        $(id).setAttribute('aria-label', `${name} recording`);
      }
    },
    get place() { return rec ? place : null; },
    sleep() {
      if (!rec) return;
      resume = playing || (resume && problem === 'offline');
      if (playing) pause();
      park();
    },
    wake() {
      if (rec && resume) { resume = false; play(); }
    },
    online() {
      if (rec && resume && problem === 'offline' && !document.hidden) { resume = false; play(); }
    },
    key(e) {
      if (!rec) return false;
      const onControl = e.target.closest?.('button, a, input');
      if (e.key === 'k' || (e.key === ' ' && !onControl)) toggle();
      else if (e.key === 'j') seekTo(place - 10);
      else if (e.key === 'n' && !$('next').disabled) onStep(1);
      else if (e.key === 'p' && !$('previous').disabled) onStep(-1);
      else if (e.key === 'f') full();
      else if (e.key === 'Escape' && saver.trimming) saver.stop();
      else if (e.key === 'Escape' && !document.fullscreenElement) onClose();
      else return false;
      return true;
    },
  };
}
