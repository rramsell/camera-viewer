// Admin: how things are going, the saves, the cameras, and the devices that are signed in.

import { FAILED, NOT_SAVED, ask, withPassword } from './ask.js';
import { $, Failure, el, explainInto, getJson, icon, postJson, signedOut, toast } from './dom.js';
import { cameraDetails, cameraWords, problems, recorderDetails, recorderWords, roughly, savesWords, viewerDetails } from './health.js';
import { connection, describe, isFinished } from './saving.js';
import { dateAt, shortDate, shownClock } from './time.js';

/** Finished saves shown before asking for more. */
const RECENT = 5;
/** How often health is asked for while it is on the screen. */
const EVERY = 5000;

/** When a device was last used. Unlike the DVR's times these are real instants. */
function lastUsed(seconds) {
  const ago = Date.now() / 1000 - seconds;
  if (ago < 120) return 'Active now';
  const words = new Intl.RelativeTimeFormat('en', { numeric: 'auto' });
  if (ago < 3600) return `Active ${words.format(-Math.round(ago / 60), 'minute')}`;
  if (ago < 86400) return `Active ${words.format(-Math.round(ago / 3600), 'hour')}`;
  return `Active ${words.format(-Math.round(ago / 86400), 'day')}`;
}

const day = seconds => new Intl.DateTimeFormat('en-US', { day: 'numeric', month: 'short', year: 'numeric' }).format(seconds * 1000);

const LOOKS = { waiting: 'save', sending: 'save', saved: 'saved', trouble: 'alert', cancelled: 'close' };

function createSavesList({ cameras }, saves) {
  const nameOf = id => cameras.find(c => c.id === id)?.name ?? `Camera ${id}`;
  let all = false, shown = '', active = false, queue = '';

  function row(job) {
    const { look, label, detail } = describe(job), name = nameOf(job.camera);
    const when = `${shortDate(dateAt(job.from))}, ${shownClock(job.from)} to ${shownClock(job.to)}`;
    const button = (what, text) => el('button', { className: 'button', textContent: text, data: { what }, aria: { label: `${text} ${name}, ${when}` },
      on: { click: async e => { e.target.disabled = true; if (!await saves.act(job.id, what)) e.target.disabled = false; } } });
    const again = !job.state.match(/^(fetching|uploading)$/) && (job.state !== 'queued' || job.error);
    return el('li', { className: 'job', data: { look, id: job.id } }, icon(LOOKS[look]),
      el('div', {}, el('b', { textContent: name }), el('p', { className: 'quiet', textContent: when }),
        el('p', { className: 'state' }, el('span', { textContent: detail ? `${label}.` : label }), detail ? ` ${detail}` : null)),
      el('div', { className: 'jobactions' }, again ? button('retry', job.state === 'saved' ? 'Save again' : 'Retry') : null, isFinished(job) ? null : button('cancel', 'Cancel')));
  }

  function show() {
    if (!active) return;
    const { proton, problem } = saves;
    const state = JSON.stringify([all, proton, problem, saves.jobs, queue, cameras]);
    if (state === shown) return;
    shown = state;
    const focused = document.activeElement?.closest?.('.job'), what = document.activeElement?.dataset?.what;
    if (problem && !proton) { $('proton').replaceChildren(explainInto(problem, saves.load, 'The saves couldn’t be loaded')); return; }
    const { ok, label, detail, steps } = connection(proton);
    $('proton').replaceChildren(el('div', { className: 'proton', data: { state: proton ?? 'checking' } }, icon(ok ? 'saved' : 'alert'),
      el('div', {}, el('b', { textContent: `Proton Drive: ${label[0].toLowerCase()}${label.slice(1)}` }), detail ? el('p', { textContent: detail }) : null, queue ? el('p', { textContent: queue }) : null,
        ...(steps ?? []).map(s => el('code', { textContent: s })))));

    const open = saves.jobs.filter(j => !isFinished(j)), done = saves.jobs.filter(isFinished).sort((a, b) => b.updated - a.updated);
    const list = [...open, ...(all ? done : done.slice(0, RECENT))];
    $('saves').replaceChildren(...!list.length
      ? [proton === 'not_set_up' ? '' : el('p', { className: 'empty', textContent: 'Nothing here yet. Open a recording and press Save.' })]
      : [el('ul', { className: 'rows' }, ...list.map(row)),
        done.length > RECENT && !all ? el('button', { className: 'button', textContent: `Show all ${done.length} finished`, on: { click: () => { all = true; show(); } } }) : '']);
    if (focused) {
      const now = [...$('saves').querySelectorAll('.job')].find(j => j.dataset.id === focused.dataset.id);
      (now?.querySelector(`[data-what="${what}"]`) ?? now?.querySelector('button') ?? $('saves').querySelector('button'))?.focus({ preventScroll: true });
    }
  }
  saves.onChange(show);
  return {
    enter() { active = true; all = false; shown = ''; show(); },
    leave() { active = false; $('saves').replaceChildren(); },
    /** What is known of the whole queue, in words. */
    say(text) { queue = text; show(); },
  };
}

function createHealth({ cameras }, savesList) {
  const open = new Set();
  let shown = '', timer, loading, active = false;

  function details(key, pairs) {
    return el('details', { className: 'details', open: open.has(key), on: { toggle: e => { if (e.target.open) open.add(key); else open.delete(key); } } },
      el('summary', { textContent: 'Details', data: { key: `${key}-details` } }),
      el('dl', {}, ...pairs.flatMap(([name, value]) => [el('dt', { textContent: name }), el('dd', { textContent: value })])));
  }

  function row(key, image, name, { look, label, detail }, pairs, ...buttons) {
    return el('li', { className: 'part', data: { part: key, look } }, icon(image),
      el('div', {}, el('b', { textContent: name }), el('p', { className: 'state' }, el('span', { textContent: detail ? `${label}.` : label }), detail ? ` ${detail}` : null)),
      buttons.length ? el('div', { className: 'jobactions' }, ...buttons) : null, details(key, pairs));
  }

  const button = (key, text, label, act) => el('button', { className: 'button', textContent: text, data: { key }, aria: { label }, on: { click: act } });

  async function restart(camera, target) {
    target.disabled = true;
    try {
      const { restarted } = await postJson(`/api/cameras/${camera.id}/restart`);
      toast(restarted ? `Restarting ${camera.name}` : `${camera.name} isn’t streaming`);
    } catch { toast(FAILED); }
    load();
  }

  async function rename(camera) {
    let name;
    const wanted = await ask({
      title: 'Rename camera', text: 'Files that are already in Proton Drive keep their names. Leave it empty to go back to the name from setup.',
      label: 'Name', action: 'Save', value: camera.name,
      submit: async text => { name = text; return [...text.trim()].length > 40 ? 'Use at most 40 characters.' : ''; },
    });
    // The button that was pressed may have been replaced in the meantime.
    const back = () => $('health').querySelector(`[data-key="rename-${camera.id}"]`)?.focus({ preventScroll: true });
    if (!wanted) { back(); return; }
    try {
      const answer = await withPassword(() => postJson(`/api/cameras/${camera.id}/name`, { name }));
      if (answer) toast('Camera renamed');
    } catch (e) { toast({ bad_name: 'That name can’t be used', not_saved: NOT_SAVED }[e.code] ?? FAILED); }
    back();
    load();
  }

  function show(health) {
    for (const c of health.cameras) {
      const mine = cameras.find(m => m.id === c.id);
      if (mine) mine.name = c.name;
    }
    savesList.say(health.saves.proton === 'not_set_up' ? '' : savesWords(health.saves));
    const state = JSON.stringify(health);
    // A button that is being pressed must not be replaced under the finger.
    if (state === shown || $('health').querySelector(':active')) return;
    shown = state;
    const found = problems(health);
    const overall = JSON.stringify(found);
    if ($('overall').dataset.shown !== overall) {
      $('overall').dataset.shown = overall;
      $('overall').replaceChildren(el('div', { className: 'overall', data: { look: found.length ? 'bad' : 'good' } }, icon(found.length ? 'alert' : 'check'),
        el('div', {}, el('b', { textContent: found.length ? (found.length > 1 ? `${found.length} things need attention` : 'One thing needs attention') : 'No problems found' }),
          ...found.map(text => el('p', { textContent: text })))));
    }
    const focused = $('health').contains(document.activeElement) ? document.activeElement.dataset.key : null;
    $('health').replaceChildren(el('ul', { className: 'rows' },
      ...health.cameras.map(c => row(`camera-${c.id}`, 'live', c.name, cameraWords(c), cameraDetails(c),
        button(`rename-${c.id}`, 'Rename', `Rename ${c.name}`, () => rename(c)),
        ...(c.streams.length ? [button(`restart-${c.id}`, 'Restart', `Restart ${c.name}`, e => restart(c, e.target))] : []))),
      row('recorder', 'recordings', 'Recorder', recorderWords(health.recorder), recorderDetails(health.recorder)),
      row('viewer', 'computer', 'This viewer', { look: 'good', label: 'Running', detail: `For ${roughly(health.uptime)}.` }, viewerDetails(health))));
    if (focused) $('health').querySelector(`[data-key="${focused}"]`)?.focus({ preventScroll: true });
  }

  async function load() {
    clearTimeout(timer);
    loading?.abort();
    const { signal } = loading = new AbortController();
    if (!shown) $('health').replaceChildren(el('div', { className: 'skeleton' }), el('div', { className: 'skeleton' }));
    try { show(await getJson('/api/health', signal)); } catch (e) {
      if (e.name === 'AbortError') return;
      shown = '';
      delete $('overall').dataset.shown;
      $('overall').replaceChildren();
      $('health').replaceChildren(explainInto(e.code, load, 'This couldn’t be loaded'));
    }
    if (active) timer = setTimeout(load, EVERY);
  }

  return {
    start() { active = true; load(); },
    stop() { active = false; clearTimeout(timer); loading?.abort(); },
  };
}

export function createAdmin(config, saves) {
  const savesList = createSavesList(config, saves), health = createHealth(config, savesList);
  const box = $('devices');
  let loading = null;

  function row(device) {
    const kind = /iPhone|Android|phone/i.test(device.label) ? 'phone' : 'computer';
    const details = [device.me ? 'This device' : lastUsed(device.last), `signed in ${day(device.created)}`,
      device.trusted ? null : 'not trusted'].filter(Boolean).join(' · ');
    return el('li', { className: 'device' }, icon(kind),
      el('div', {}, el('b', { textContent: device.label }), el('p', { className: 'quiet', textContent: details })),
      device.me ? null : el('button', { className: 'button', textContent: 'Remove', aria: { label: `Remove ${device.label}` },
        on: { click: e => remove(e.target, { id: device.id }, 'Device signed out') } }));
  }

  async function load() {
    loading?.abort();
    const { signal } = loading = new AbortController();
    if (!box.querySelector('li')) box.replaceChildren(el('div', { className: 'skeleton' }), el('div', { className: 'skeleton' }));
    try {
      const list = await getJson('/api/devices', signal);
      box.replaceChildren(el('ul', { className: 'rows' }, ...list.map(row)));
      $('remove-others').hidden = list.length < 2;
    } catch (e) {
      if (e.name !== 'AbortError') box.replaceChildren(explainInto(e.code, load));
    }
  }

  async function remove(button, form, done) {
    button.disabled = true;
    try {
      const answer = await withPassword(async () => {
        const reply = await fetch('/devices', { method: 'POST', body: new URLSearchParams(form) });
        if (new URL(reply.url).pathname === '/login') { signedOut(); return new Promise(() => {}); }
        if (!reply.ok) throw new Failure((await reply.json().catch(() => ({}))).error);
        return true;
      });
      button.disabled = false;
      if (!answer) return;
      toast(done);
      await load();
      $('admin').querySelector('.device .button, .actions .button:not([hidden])')?.focus();
    } catch (e) {
      button.disabled = false;
      const unsaved = e.code === 'not_saved';
      toast(unsaved ? `${done} for now. This couldn’t be written down, so it may be undone when the viewer restarts.` : FAILED);
      if (unsaved) await load();
    }
  }

  $('remove-others').addEventListener('click', async e => {
    await remove(e.target, { others: '1' }, 'All other devices signed out');
    e.target.disabled = false;
  });

  return {
    enter() { document.title = 'Admin · Home Cameras'; $('remove-others').hidden = true; savesList.enter(); saves.start(); health.start(); load(); },
    leave() { loading?.abort(); saves.stop(); health.stop(); savesList.leave(); },
    sleep() { saves.stop(); health.stop(); },
    wake() { saves.start(); health.start(); load(); },
    online() { saves.start(); health.start(); load(); },
  };
}
