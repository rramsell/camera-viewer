// Recordings: a month to choose a day from, the day's recordings, and the player.
//
// What is chosen is in the address: `date`, `cam` if only one is shown, and `play`,
// which is the camera and start of the recording being played, as 1@2026-12-10T08:00:00.

import { $, el, explainInto, getJson, setText } from './dom.js';
import { createPlayer } from './player.js';
import { summary } from './saving.js';
import { dayView, latestDay, merge, weeks } from './calendar.js';
import { TARGET, clampScale, fit, labelStep, layout, zoomInto } from './timeline.js';
import { WEEKDAYS, addMonths, format, hourLabel, length, longDate, monthTitle, parse, shownClock, startOfDay, today } from './time.js';

const LOOKS = { yes: 'recordings', no: 'no recordings', future: 'not yet', loading: 'still loading', failed: 'couldn’t be loaded' };

export function createRecordings({ cameras }, router, saves) {
  // Read each time, since Admin can change them.
  const names = { get: id => cameras.find(c => c.id === id)?.name, has: id => cameras.some(c => c.id === id) };
  let active = false, date = null, cam = null, playKey = null;
  let month = null, known = {}, pending = true, monthError = null, monthTimer = null, monthLoad = null;
  let day = null, dayLoad = null, dayTimer = null, dayError = null, dayShown = '';
  let scale = 0, playhead = null;

  const cams = () => (cam ? [cam] : cameras.map(c => c.id));
  const calendarOptions = () => ({ known, cams: cams(), today: today(), pending });
  const player = createPlayer(saves, { onClose: closePlayer, onStep: step, onMove: movePlayhead });

  function address(changes) {
    const now = { date, cam, play: playKey, ...changes }, query = new URLSearchParams();
    for (const [k, v] of Object.entries(now)) if (v) query.set(k, v);
    return `/recordings${query.size ? `?${query}`.replaceAll('%3A', ':').replaceAll('%40', '@') : ''}`;
  }

  // ---- The month

  async function loadMonth() {
    clearTimeout(monthTimer);
    monthLoad?.abort();
    const { signal } = monthLoad = new AbortController();
    let wait = 60_000;
    try {
      const reply = await getJson(`/api/recordings/days?month=${month}`, signal);
      known = merge(known, reply);
      pending = reply.pending;
      monthError = reply.pending ? null : reply.error;
      if (pending) wait = 1000; else if (monthError) wait = 15_000;
    } catch (e) {
      if (e.name === 'AbortError') return;
      pending = false;
      monthError = e.code;
      wait = 15_000;
    }
    showMonth();
    if (!date) chooseLatest();
    // Only the current month can still change.
    if (wait < 60_000 || month === today().slice(0, 7)) monthTimer = setTimeout(loadMonth, wait);
  }

  function chooseLatest() {
    const latest = latestDay(weeks(month).flat().filter(Boolean), calendarOptions());
    if (latest) router.replace(address({ date: latest }));
    else showDay(latest === null);
  }

  function showMonth() {
    const options = calendarOptions();
    setText($('month'), monthTitle(month));
    $('month-on').disabled = month >= today().slice(0, 7);
    $('month-back').disabled = month <= '2000-01';
    const focused = document.activeElement?.dataset?.date;
    $('days').replaceChildren(...weeks(month).flat().map(d => {
      if (!d) return el('span');
      const { look, selectable } = dayView(d, options);
      return el('button', {
        className: 'date', textContent: Number(d.slice(8)), disabled: !selectable, data: { date: d, look },
        aria: { label: `${longDate(d)}, ${LOOKS[look]}`, pressed: selectable ? d === date : undefined, current: d === options.today ? 'date' : undefined },
        on: { click: () => chooseDay(d) },
      });
    }));
    if (focused) $('days').querySelector(`[data-date="${focused}"]`)?.focus({ preventScroll: true });
    const note = $('month-note');
    note.hidden = !monthError;
    if (monthError && note.dataset.code !== monthError) {
      note.replaceChildren(explainInto(monthError, () => { pending = true; monthError = null; showMonth(); loadMonth(); }, 'Some days couldn’t be loaded'));
    }
    note.dataset.code = monthError ?? '';
  }

  function changeMonth(by) {
    month = addMonths(month, by);
    pending = true;
    monthError = null;
    showMonth();
    loadMonth();
  }

  $('days').addEventListener('keydown', e => {
    const by = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7 }[e.key];
    if (!by) return;
    e.preventDefault();
    const all = [...$('days').children];
    // Days that can't be chosen can't have the focus either, so pass over them.
    for (let i = all.indexOf(e.target) + by; all[i]; i += by) if (all[i].disabled === false) { all[i].focus(); return; }
  });

  // ---- The day

  function chooseDay(d) {
    // Choosing a day that is being played from keeps the player as it is.
    if (d !== date) router.replace(address({ date: d }));
    $('day').scrollIntoView({ block: 'nearest', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
  }

  async function loadDay() {
    clearTimeout(dayTimer);
    dayLoad?.abort();
    if (!date) return;
    const { signal } = dayLoad = new AbortController(), wanted = date;
    try {
      const reply = await getJson(`/api/recordings?date=${wanted}`, signal);
      const midnight = startOfDay(wanted);
      const failed = reply.cameras.filter(c => !c.recordings);
      // One that fails to refresh keeps the recordings it had.
      const list = reply.cameras.flatMap(c => c.recordings
        ? c.recordings.map(r => ({ cam: c.id, name: names.get(c.id), start: parse(r.start), end: parse(r.end) }))
        : day?.list.filter(r => r.cam === c.id) ?? []);
      list.sort((a, b) => a.start - b.start || a.cam - b.cam);
      day = { midnight, list, failed };
      dayError = null;
      const states = Object.fromEntries(reply.cameras.map(c => [c.id, c.recordings ? (c.recordings.length ? 'yes' : 'no') : 'unknown']));
      known = merge(known, { pending: false, days: [{ date: wanted, cameras: states }] });
      showMonth();
    } catch (e) {
      if (e.name === 'AbortError') return;
      dayError = e.code;
    }
    showDay();
    syncPlayer();
    // The server tries a failed search again after 10 s, so Retry may be too early.
    if (dayError || day.failed.length) dayTimer = setTimeout(loadDay, 11_000);
    else if (wanted === today()) dayTimer = setTimeout(loadDay, 30_000);
  }

  const shown = () => day?.list.filter(r => !cam || r.cam === cam) ?? [];
  const keyOf = r => `${r.cam}@${format(r.start)}`;

  let noneThisMonth = false;
  function showDay(noneInMonth = false) {
    noneThisMonth = noneInMonth;
    const list = shown(), failed = day?.failed.filter(c => !cam || c.id === cam) ?? [];
    const saved = list.map(r => summary(r, saves.jobs));
    const state = JSON.stringify([date, cam, playKey, list, saved, failed, dayError, !day, noneInMonth]);
    if (state === dayShown) return;
    dayShown = state;
    const loading = !day && !dayError && !noneInMonth;
    $('day').setAttribute('aria-busy', loading);
    setText($('date'), date ? longDate(date) : noneInMonth ? 'No recordings' : 'Loading…');
    const total = list.reduce((sum, r) => sum + r.end - r.start, 0);
    setText($('count'), list.length ? `${list.length} recording${list.length > 1 ? 's' : ''}, ${length(total)}` : loading ? 'Loading' : '');
    $('timeline').hidden = noneInMonth || (!list.length && !loading);

    const notes = [];
    if (dayError) notes.push(explainInto(dayError, reloadDay, 'This day couldn’t be loaded'));
    for (const code of new Set(failed.map(c => c.error))) {
      const which = failed.filter(c => c.error === code).map(c => names.get(c.id));
      const all = which.length === cameras.length && which.length > 1;
      notes.push(explainInto(code, reloadDay, all ? 'This day couldn’t be loaded' : `Couldn’t load ${which.join(', ')}`));
    }
    if (noneInMonth) notes.push(el('p', { className: 'empty', textContent: 'There is nothing in this month. Try an earlier one.' }));
    else if (day && !list.length && !failed.length && !dayError) {
      notes.push(el('p', { className: 'empty', textContent: cam ? `${names.get(cam)} has no recordings on this day.` : 'There are no recordings on this day.' }));
    }
    $('day-notes').replaceChildren(...notes);

    const focused = document.activeElement?.dataset?.key;
    $('list').replaceChildren(...loading ? [1, 2, 3, 4].map(() => el('li', { className: 'skeleton' })) : list.map((r, i) => {
      const key = keyOf(r), said = saved[i];
      return el('li', {}, el('button', { className: 'recording', data: { key }, aria: { current: key === playKey ? 'true' : undefined }, on: { click: () => openPlayer(r) } },
        el('time', { textContent: shownClock(r.start) }), el('span', { className: 'name', textContent: r.name }, said && el('small', { textContent: said.label, data: { look: said.look } })), el('span', { className: 'quiet', textContent: length(r.end - r.start) })));
    }));
    if (focused) $('list').querySelector(`[data-key="${focused}"]`)?.focus({ preventScroll: true });
    showTimeline();
    showNeighbours();
  }

  saves.onChange(() => { if (active) showDay(noneThisMonth); });

  function reloadDay() { dayError = null; if (day) day.failed = []; showDay(); loadDay(); }

  function showFilter() {
    if (cameras.length < 2) { $('filter').hidden = true; return; }
    const chip = (id, name) => el('button', { className: 'chip', textContent: name, aria: { pressed: cam === id }, data: { cam: id ?? '' },
      on: { click: () => router.replace(address({ cam: id })) } });
    const focused = $('filter').contains(document.activeElement) ? document.activeElement.dataset.cam : null;
    $('filter').replaceChildren(chip(null, 'All'), ...cameras.map(c => chip(c.id, c.name)));
    if (focused !== null) $('filter').querySelector(`[data-cam="${focused}"]`)?.focus();
  }

  // ---- The timeline

  const track = $('track'), marks = $('marks');
  // Marks at either end of the day reach half a target beyond it.
  const room = () => Math.max(track.clientWidth - TARGET, 200);

  function showTimeline() {
    if (!active || $('timeline').hidden) return;
    scale = clampScale(scale, room());
    marks.style.width = `${86400 * scale}px`;
    const hours = labelStep(scale), nodes = [];
    for (let h = 0; h <= 24; h += hours) {
      const label = el('span', { className: 'hour', textContent: hourLabel(Math.round(h * 3600)) });
      label.style.left = `${h * 3600 * scale}px`;
      nodes.push(label);
    }
    const list = shown().map(r => ({ ...r, whole: r, start: r.start - day.midnight, end: r.end - day.midnight }));
    for (const group of layout(list, scale)) {
      const { items, left, right } = group, first = items[0];
      const what = items.length > 1 ? `${items.length} recordings from ${shownClock(items[0].whole.start)}` : `${first.name}, ${shownClock(first.whole.start)}, ${length(first.end - first.start)}`;
      const button = el('button', { className: items.length > 1 ? 'mark group' : 'mark', title: what, aria: { label: what, current: items.some(r => keyOf(r.whole) === playKey) ? 'true' : undefined },
        on: { click: () => chooseGroup(group) } });
      button.style.left = `${left}px`;
      button.style.width = `${right - left}px`;
      for (const r of items) {
        const bar = el('i', { className: keyOf(r.whole) === playKey ? 'on' : '' });
        const from = Math.max(0, r.start) * scale, to = Math.min(86400, r.end) * scale;
        bar.style.left = `${from - left}px`;
        bar.style.width = `${Math.max(3, to - from)}px`;
        button.append(bar);
      }
      if (items.length > 1) button.append(el('b', { textContent: items.length }));
      nodes.push(button);
    }
    playhead = el('span', { className: 'playhead', hidden: true });
    marks.replaceChildren(...nodes, playhead);
    movePlayhead(player.place);
    $('zoom-out').disabled = scale <= fit(room()) * 1.01;
    $('zoom-in').disabled = zoomInto({ from: 0, to: 1 }, scale, room()) === null;
  }

  /** Zooms, keeping `centre` (seconds from midnight) in the middle. */
  function zoom(next, centre = (track.scrollLeft + room() / 2) / scale) {
    scale = clampScale(next, room());
    showTimeline();
    track.scrollLeft = centre * scale - room() / 2;
  }

  function chooseGroup(group) {
    const next = group.items.length > 1 && zoomInto(group, scale, room());
    if (!next) { openPlayer(group.items[0].whole); return; }
    const centre = (group.from + group.to) / 2;
    zoom(next, centre);
    // The one that was pressed is gone, so the focus goes to what took its place.
    const middle = centre * scale;
    const near = [...marks.querySelectorAll('.mark')].sort((a, b) => Math.abs(a.offsetLeft + a.offsetWidth / 2 - middle) - Math.abs(b.offsetLeft + b.offsetWidth / 2 - middle))[0];
    near?.focus({ preventScroll: true });
  }

  function movePlayhead(time) {
    if (!playhead) return;
    const at = time === null || !day ? -1 : time - day.midnight;
    playhead.hidden = at < 0 || at > 86400;
    playhead.style.left = `${at * scale}px`;
  }

  $('zoom-in').addEventListener('click', () => zoom(scale * 3));
  $('zoom-out').addEventListener('click', () => zoom(scale / 3));
  track.addEventListener('wheel', e => {
    if (!e.ctrlKey) return;
    e.preventDefault();
    zoom(scale * (e.deltaY < 0 ? 1.25 : 0.8));
  }, { passive: false });
  let width = 0;
  new ResizeObserver(() => {
    if (track.clientWidth === width) return;
    const whole = !width || scale <= (width - TARGET) / 86400 * 1.01;
    width = track.clientWidth;
    if (whole) scale = 0;
    showTimeline();
  }).observe(track);

  // ---- The player

  function openPlayer(r) {
    const url = address({ play: keyOf(r) });
    if (playKey) router.replace(url); else router.push(url, { player: true });
  }

  function closePlayer() {
    if (history.state?.player) history.back(); else router.replace(address({ play: null }));
  }

  function neighbour(by) {
    const now = day?.list.find(r => keyOf(r) === playKey);
    if (!now) return undefined;
    const list = shown();
    const i = list.indexOf(now);
    if (i >= 0) return list[i + by];
    // The filter hides the one that is playing.
    return by > 0 ? list.find(r => r.start > now.start) : list.findLast(r => r.start < now.start);
  }
  function step(by) { const r = neighbour(by); if (r) openPlayer(r); }
  function showNeighbours() { player.neighbours(!!neighbour(-1), !!neighbour(1)); }

  let loaded = null;
  /** Makes the player match the address, once the day's recordings are known. */
  function syncPlayer() {
    $('recordings').classList.toggle('watching', !!playKey);
    $('no-player').hidden = !!playKey;
    if (!playKey) {
      if (loaded) player.close();
      loaded = null;
      return;
    }
    if (loaded === playKey || !day) return;
    const r = day.list.find(x => keyOf(x) === playKey);
    if (!r) {
      if (!day.failed.length) router.replace(address({ play: null }));
      return;
    }
    loaded = playKey;
    const left = JSON.parse(sessionStorage.getItem('left') ?? 'null');
    sessionStorage.removeItem('left');
    player.load(r, left?.play === playKey ? left.at : r.start);
    document.title = `${r.name}, ${shownClock(r.start)} · Home Cameras`;
    showNeighbours();
  }

  /** So that reloading, or coming back to a page Android had closed, carries on from here. */
  function remember() {
    if (active && playKey && player.place) sessionStorage.setItem('left', JSON.stringify({ play: playKey, at: Math.floor(player.place) }));
  }
  addEventListener('pagehide', remember);

  // ---- The address

  function update(query) {
    const text = query.get('date');
    const wanted = /^20\d\d-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])$/.test(text ?? '') ? text : null;
    const wantedCam = names.has(Number(query.get('cam'))) ? Number(query.get('cam')) : null;
    const newPlay = query.get('play');
    if (newPlay !== playKey || wanted !== date) document.title = 'Recordings · Home Cameras';
    // Back to a time before a day was chosen: the chosen one still stands.
    if (wanted && wanted !== date) {
      date = wanted;
      day = dayError = null;
      scale = 0;
      loadDay();
    }
    cam = wantedCam;
    playKey = newPlay;
    showMonth();
    showFilter();
    showDay();
    syncPlayer();
  }

  $('month-back').addEventListener('click', () => changeMonth(-1));
  $('month-on').addEventListener('click', () => changeMonth(1));
  for (let i = 0; i < 7; i++) $('weekdays').append(el('span', { textContent: WEEKDAYS[i][0] }));

  function stopLoading() {
    clearTimeout(monthTimer);
    clearTimeout(dayTimer);
    monthLoad?.abort();
    dayLoad?.abort();
  }

  return {
    enter(query) {
      active = true;
      for (const r of day?.list ?? []) r.name = names.get(r.cam);
      showFilter();
      saves.start();
      dayShown = '';
      date = null;
      month = (/^20\d\d-(0[1-9]|1[0-2])-\d\d$/.test(query.get('date') ?? '') ? query.get('date') : today()).slice(0, 7);
      pending = true;
      update(query);
      loadMonth();
    },
    update,
    leave() {
      active = false;
      saves.stop();
      stopLoading();
      playKey = null;
      syncPlayer();
      day = null;
    },
    sleep() { remember(); player.sleep(); saves.stop(); stopLoading(); },
    wake() { sessionStorage.removeItem('left'); saves.start(); loadMonth(); loadDay(); player.wake(); },
    online() { saves.start(); loadMonth(); loadDay(); player.online(); },
    key: e => player.key(e),
  };
}
