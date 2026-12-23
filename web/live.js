// Live view: one camera large, the others as pictures to switch to.

import { $, canPlay, checkSignedIn, dropVideo, el, openVideo, report, setText, signedOut, socketUrl, toast, toggleFull } from './dom.js';

const CODECS = ['avc1.640028', 'avc1.4D4028', 'avc1.640032', 'avc1.42E01E'];
/** Seconds without a new picture until the connection is given up, though it is open. */
const STALLED = 5;
/** The same before the first picture, which takes up to 6 s at low quality. */
const NEVER_STARTED = 12;
/** Seconds that the picture must move after a stall before it is called live again. */
const TRUSTED = 3;

const WORDS = { connecting: 'Connecting', playing: 'Live', retry: 'Reconnecting', error: 'Not available' };

export function createLive({ cameras, codec: serverCodec }) {
  const codec = [serverCodec, ...CODECS].find(canPlay) ?? serverCodec;
  const stage = $('stage'), poster = $('poster');
  const cards = new Map(), pictures = new Map();
  let quality = localStorage.getItem('quality') === 'sub' ? 'sub' : 'main';
  let current = cameras.find(c => c.id === Number(localStorage.getItem('camera'))) ?? cameras[0];
  let run = null, retryTimer = null, retries = 0, pictureTimer = null, active = false;
  let doubtful = false;

  function status(state, message = 'Connecting…') {
    stage.dataset.state = state;
    $('live-status').dataset.state = state;
    setText($('live-status').querySelector('span'), WORDS[state]);
    setText($('live-message'), message);
  }

  function stop() {
    clearTimeout(retryTimer);
    const old = run;
    run = null;
    old?.socket?.close();
    if (old) dropVideo(old.video);
  }

  function retry(why) {
    report(`cam ${current.id} (${quality}): restart: ${why}`);
    stop();
    retries++;
    status('retry', !navigator.onLine ? 'Waiting for the network…'
      : retries > 2 ? 'Having trouble reaching this camera. Still trying…' : 'Reconnecting…');
    retryTimer = setTimeout(start, Math.min(1000 * retries, 5000));
    checkSignedIn();
  }

  function start() {
    stop();
    if (!canPlay(codec)) { status('error', 'This browser can’t play the video'); return; }
    if (!retries) status('connecting');
    const my = { queue: [], buffer: null, socket: null, started: false, at: 0, still: 0, moving: 0 };
    const live = () => run === my;
    Object.assign(my, openVideo(source => {
      if (!live()) return;
      my.buffer = source.addSourceBuffer(`video/mp4; codecs="${codec}"`);
      my.buffer.mode = 'sequence';
      my.buffer.addEventListener('updateend', () => { if (live()) pump(my); });
      my.buffer.addEventListener('error', () => { if (live()) retry('source buffer error'); });
      const socket = my.socket = new WebSocket(socketUrl(`/ws/${current.id}?q=${quality}`));
      socket.binaryType = 'arraybuffer';
      socket.onmessage = e => { if (live()) { my.queue.push(e.data); pump(my); } };
      socket.onclose = e => {
        if (!live()) return;
        if (e.code === 4001) { stop(); signedOut(); } else retry(`socket closed ${e.code}`);
      };
    }));
    run = my;
    my.video.autoplay = true;
    my.video.addEventListener('playing', () => {
      my.started = true;
      // What the server had kept plays even if nothing new comes, so wait and see.
      if (live() && !doubtful) { retries = 0; status('playing'); }
    });
    my.video.addEventListener('error', () => {
      if (live()) retry(`video error ${my.video.error?.code} ${my.video.error?.message}`);
    });
    poster.after(my.video);
  }

  /**
   * Once a second: a connection can go silent without closing, which leaves the last
   * picture standing. This counts its own turns instead of reading a clock, so that a
   * phone that was asleep is not taken for one that has waited all that time.
   */
  function watch() {
    if (!run) return;
    const { currentTime } = run.video;
    const moved = run.started && currentTime !== run.at;
    run.at = currentTime;
    run.still = moved ? 0 : run.still + 1;
    run.moving = moved ? run.moving + 1 : 0;
    if (run.still >= (run.started ? STALLED : NEVER_STARTED)) {
      doubtful = true;
      retry('no new picture');
    } else if (doubtful && run.moving >= TRUSTED) {
      doubtful = false;
      retries = 0;
      status('playing');
    }
  }
  setInterval(watch, 1000);

  function pump({ buffer, source, queue, video }) {
    if (!buffer || buffer.updating || source.readyState !== 'open') return;
    if (queue.length) {
      try { buffer.appendBuffer(queue.shift()); } catch (e) { retry(`append failed: ${e.name}`); }
      return;
    }
    const { buffered } = buffer;
    if (!buffered.length) return;
    const from = buffered.start(0), to = buffered.end(buffered.length - 1);
    if (video.currentTime < from) video.currentTime = from;
    const lag = to - video.currentTime;
    if (lag > 3) { video.currentTime = to - 0.3; video.playbackRate = 1; }
    else video.playbackRate = lag > 0.8 ? 1.15 : 1;
    if (video.paused) video.play().catch(() => {});
    if (to - from > 30 && video.currentTime - from > 10) buffer.remove(from, video.currentTime - 5);
  }

  function showPoster() {
    const url = pictures.get(current.id);
    poster.hidden = !url;
    if (url) poster.src = url;
  }

  function select(camera) {
    current = camera;
    doubtful = false;
    localStorage.setItem('camera', camera.id);
    retries = 0;
    setText($('live-name'), camera.name);
    document.title = `${camera.name} · Home Cameras`;
    for (const [id, card] of cards) card.setAttribute('aria-pressed', id === camera.id);
    showPoster();
    start();
  }

  function step(by) {
    if (cameras.length > 1) select(cameras[(cameras.indexOf(current) + by + cameras.length) % cameras.length]);
  }

  function refreshPictures() {
    for (const { id } of cameras) {
      const image = new Image();
      image.onload = () => {
        pictures.set(id, image.src);
        const picture = cards.get(id).querySelector('img');
        picture.src = image.src;
        picture.hidden = false;
        if (id === current.id && stage.dataset.state !== 'playing') showPoster();
      };
      image.src = `/snap/${id}?t=${Date.now()}`;
    }
  }

  function savePicture() {
    const video = run?.video;
    if (!video?.videoWidth) { toast('Wait for the live video first'); return; }
    const canvas = el('canvas', { width: video.videoWidth, height: video.videoHeight });
    canvas.getContext('2d').drawImage(video, 0, 0);
    const now = new Date(), two = n => String(n).padStart(2, '0');
    const stamp = [now.getFullYear(), now.getMonth() + 1, now.getDate(), now.getHours(), now.getMinutes(), now.getSeconds()].map(two).join('-');
    canvas.toBlob(blob => {
      const url = URL.createObjectURL(blob);
      el('a', { href: url, download: `${current.name.replace(/\s+/g, '-')}-${stamp}.jpg` }).click();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
      toast('Picture saved');
    }, 'image/jpeg', 0.92);
  }

  function showQuality() {
    for (const b of $('quality').children) b.setAttribute('aria-pressed', b.dataset.quality === quality);
  }

  cameras.forEach((camera, i) => {
    const card = el('button', { className: 'camera', title: i < 9 ? `Press ${i + 1}` : '', on: { click: () => { if (camera !== current) select(camera); } } },
      el('span', { className: 'thumb' }, el('img', { alt: '', hidden: true })),
      el('span', { className: 'name', textContent: camera.name }));
    cards.set(camera.id, card);
    $('cameras').append(card);
  });
  $('live').classList.toggle('single', cameras.length < 2);

  $('quality').addEventListener('click', e => {
    const wanted = e.target.dataset.quality;
    if (!wanted || wanted === quality) return;
    quality = wanted;
    localStorage.setItem('quality', quality);
    showQuality();
    toast(quality === 'main' ? 'HD picture' : 'Saver: uses less data');
    select(current);
  });
  const full = () => toggleFull(stage, run?.video);
  $('live-full').addEventListener('click', full);
  $('live-unfull').addEventListener('click', full);
  $('picture').addEventListener('click', savePicture);

  let touch = null;
  stage.addEventListener('touchstart', e => {
    touch = e.touches.length === 1 ? { x: e.touches[0].clientX, y: e.touches[0].clientY } : null;
  }, { passive: true });
  stage.addEventListener('touchend', e => {
    if (!touch) return;
    const dx = e.changedTouches[0].clientX - touch.x, dy = e.changedTouches[0].clientY - touch.y;
    touch = null;
    if (Math.abs(dx) > 50 && Math.abs(dx) > Math.abs(dy) * 1.5) step(dx < 0 ? 1 : -1);
  }, { passive: true });

  function wake() {
    if (!active) return;
    select(current);
    refreshPictures();
    clearInterval(pictureTimer);
    pictureTimer = setInterval(refreshPictures, 20_000);
  }
  function sleep() {
    clearInterval(pictureTimer);
    stop();
  }

  showQuality();
  return {
    enter() {
      active = true;
      // Admin can change them.
      for (const c of cameras) setText(cards.get(c.id).querySelector('.name'), c.name);
      if (!document.hidden) wake();
    },
    leave() { active = false; sleep(); },
    wake,
    sleep,
    online() { if (active && !document.hidden && stage.dataset.state === 'retry') { retries = 0; start(); } },
    key(e) {
      if (e.key === 'ArrowRight') step(1);
      else if (e.key === 'ArrowLeft') step(-1);
      else if (e.key === 'f') full();
      else if (/^[1-9]$/.test(e.key) && cameras[e.key - 1]) select(cameras[e.key - 1]);
      else return false;
      return true;
    },
  };
}
